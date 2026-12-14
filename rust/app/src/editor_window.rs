use std::{
    collections::{HashMap, HashSet},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, WindowEvent};
use tokio::sync::{oneshot, watch};
use uuid::Uuid;

use crate::{app_lock::AppLock, desktop_window, release_window_services};

const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
const SAVE_TIMEOUT: Duration = Duration::from_secs(30);
const ACTION_TIMEOUT: Duration = Duration::from_secs(8);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(120);
const DIRTY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CONTENT: usize = 10 * 1024 * 1024;

#[derive(Deserialize, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Snapshot {
    editor_id: String,
    session_id: String,
    sftp_tab_id: String,
    host_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    host_label: Option<String>,
    remote_path: String,
    file_name: String,
    language_id: String,
    content: String,
    baseline_content: String,
    word_wrap: bool,
    view_state: Value,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            editor_id: String::new(),
            session_id: String::new(),
            sftp_tab_id: String::new(),
            host_id: String::new(),
            host_label: None,
            remote_path: String::new(),
            file_name: String::new(),
            language_id: "plaintext".into(),
            content: String::new(),
            baseline_content: String::new(),
            word_wrap: false,
            view_state: Value::Null,
        }
    }
}

impl Snapshot {
    fn checked(mut self, needs_name: bool) -> Result<Self, String> {
        self.editor_id = self.editor_id.trim().to_owned();
        self.file_name = self.file_name.trim().to_owned();
        if self.editor_id.is_empty()
            || self.session_id.is_empty()
            || self.sftp_tab_id.is_empty()
            || self.host_id.is_empty()
            || self.remote_path.is_empty()
            || (needs_name && self.file_name.is_empty())
            || self.content.len() > MAX_CONTENT
            || self.baseline_content.len() > MAX_CONTENT
        {
            return Err("Invalid editor payload".into());
        }
        if self.language_id.is_empty() {
            self.language_id = "plaintext".into();
        }
        if !self.view_state.is_object() && !self.view_state.is_array() {
            self.view_state = Value::Null;
        }
        Ok(self)
    }
}

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ReplyKind {
    Open,
    Close,
    Save,
    Dock,
    Dirty,
}

struct Request {
    target: String,
    kind: ReplyKind,
    reported_pending: bool,
    reply: oneshot::Sender<Value>,
}

struct Tab {
    owner: String,
    opened: watch::Sender<Option<bool>>,
}

struct Editor {
    label: String,
    ready: watch::Sender<bool>,
    native_close: bool,
}

#[derive(Default)]
struct State {
    editor: Option<Editor>,
    tabs: IndexMap<String, Tab>,
    requests: HashMap<Uuid, Request>,
    closing_sources: HashSet<String>,
}

#[derive(Default)]
pub struct EditorWindows {
    state: Mutex<State>,
    creation: tokio::sync::Mutex<()>,
    close: tokio::sync::Mutex<()>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloseRequest {
    #[serde(default)]
    editor_ids: Vec<String>,
    #[serde(default)]
    force: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Remap {
    from_session_id: String,
    to_session_id: String,
}

impl EditorWindows {
    #[cfg(windows)]
    pub(crate) async fn can_apply_update(&self, app: &AppHandle, labels: &[String]) -> bool {
        let deadline = (SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            + DIRTY_TIMEOUT)
            .as_millis();
        let checks = labels
            .iter()
            .filter(|label| !label.starts_with("terminal-popup-"))
            .map(|label| async move {
                self.call(
                    app,
                    label,
                    "netcatty:query-dirty-editors",
                    ReplyKind::Dirty,
                    json!({ "deadline": deadline }),
                    DIRTY_TIMEOUT,
                )
                .await
                .is_ok_and(|reply| reply["hasDirty"].as_bool() == Some(false))
            });
        futures_util::future::join_all(checks)
            .await
            .into_iter()
            .all(|clean| clean)
    }

    async fn call(
        &self,
        app: &AppHandle,
        target: &str,
        event: &str,
        kind: ReplyKind,
        mut payload: Value,
        wait: Duration,
    ) -> Result<Value, String> {
        let (request, result) = self.register_request(target, kind);
        payload["requestId"] = json!(request);
        let emitted = app
            .get_webview_window(target)
            .ok_or_else(|| "Target window is gone".to_owned())
            .and_then(|window| {
                window
                    .emit_to(target, event, payload)
                    .map_err(|err| err.to_string())
            });
        if let Err(error) = emitted {
            self.state.lock().unwrap().requests.remove(&request);
            return Err(error);
        }
        self.wait_for_reply(request, result, wait).await
    }

    fn register_request(&self, target: &str, kind: ReplyKind) -> (Uuid, oneshot::Receiver<Value>) {
        let request = Uuid::new_v4();
        let (reply, result) = oneshot::channel();
        self.state.lock().unwrap().requests.insert(
            request,
            Request {
                target: target.into(),
                kind,
                reported_pending: false,
                reply,
            },
        );
        (request, result)
    }

    async fn wait_for_reply(
        &self,
        request: Uuid,
        result: oneshot::Receiver<Value>,
        wait: Duration,
    ) -> Result<Value, String> {
        match tokio::time::timeout(wait, result).await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(_)) => Err("Target window is gone".into()),
            Err(_) => {
                let pending = self.state.lock().unwrap().requests.remove(&request);
                // Only a silent dirty check may fail open. A transfer in
                // progress, a lost target or a late reply must never authorize close.
                if pending
                    .is_some_and(|entry| entry.kind == ReplyKind::Dirty && !entry.reported_pending)
                {
                    return Ok(json!({"hasDirty": false}));
                }
                Err("Timed out waiting for editor window".into())
            }
        }
    }

    fn accept_reply(&self, label: &str, kind: ReplyKind, payload: Value) {
        let Some(request) = payload["requestId"]
            .as_str()
            .and_then(|id| Uuid::parse_str(id).ok())
        else {
            return;
        };
        let mut state = self.state.lock().unwrap();
        let Some(entry) = state
            .requests
            .get_mut(&request)
            .filter(|entry| entry.target == label && entry.kind == kind)
        else {
            return;
        };
        if kind == ReplyKind::Dirty && payload["pending"].as_bool() == Some(true) {
            entry.reported_pending = true;
            return;
        }
        if let Some(entry) = state.requests.remove(&request) {
            let _ = entry.reply.send(payload);
        }
    }

    async fn ensure(
        &self,
        owner: &WebviewWindow,
        title: &str,
    ) -> Result<(WebviewWindow, watch::Receiver<bool>, bool), String> {
        let _creating = self.creation.lock().await;
        let app = owner.app_handle();
        {
            let state = self.state.lock().unwrap();
            if let Some(editor) = &state.editor {
                let window = app
                    .get_webview_window(&editor.label)
                    .ok_or("Editor window is closing")?;
                if editor.native_close {
                    return Err("Editor window is closing".into());
                }
                return Ok((window, editor.ready.subscribe(), true));
            }
        }
        let label = format!("editor-window-{}", Uuid::new_v4());
        let (ready, receiver) = watch::channel(false);
        self.state.lock().unwrap().editor = Some(Editor {
            label: label.clone(),
            ready,
            native_close: false,
        });
        let builder = desktop_window(app, &label, "index.html#/editor-window")
            .title(title)
            .inner_size(1100.0, 760.0)
            .min_inner_size(640.0, 420.0)
            .visible(false);
        let builder = if let Ok(Some(monitor)) = owner.current_monitor() {
            let area = monitor.work_area();
            let scale = monitor.scale_factor();
            let position = area.position.to_logical::<f64>(scale);
            let size = area.size.to_logical::<f64>(scale);
            builder.position(
                (position.x + (size.width - 1100.0) / 2.0 + 0.5).floor(),
                (position.y + (size.height - 760.0) / 2.0 + 0.5).floor(),
            )
        } else {
            builder.center()
        };
        let window = builder.build().map_err(|error| {
            self.window_closed(app, &label);
            error.to_string()
        })?;
        let handle = app.clone();
        window.on_window_event(move |event| match event {
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                native_close(handle.clone(), label.clone());
            }
            WindowEvent::Destroyed => release_window_services(&handle, &label),
            _ => {}
        });
        Ok((window, receiver, false))
    }

    async fn open(&self, owner: &WebviewWindow, snapshot: Snapshot) -> Result<bool, String> {
        let (opened, _) = watch::channel(None);
        let focus = {
            let mut state = self.state.lock().unwrap();
            if state.closing_sources.contains(owner.label()) {
                return Err("Source window is closing".into());
            }
            if state
                .editor
                .as_ref()
                .is_some_and(|current| current.native_close)
            {
                return Err("Editor window is closing".into());
            }
            if let Some(tab) = state.tabs.get(&snapshot.editor_id) {
                if tab.owner != owner.label() || *tab.opened.borrow() != Some(true) {
                    return Err("Editor tab is already opening".into());
                }
                true
            } else {
                state.tabs.insert(
                    snapshot.editor_id.clone(),
                    Tab {
                        owner: owner.label().into(),
                        opened,
                    },
                );
                false
            }
        };
        if focus {
            let editor = self
                .editor(owner.app_handle())
                .ok_or("Editor window is gone")?;
            editor
                .emit_to(
                    editor.label(),
                    "netcatty:editor-activate",
                    json!({"editorId": snapshot.editor_id}),
                )
                .map_err(|err| err.to_string())?;
            show(&editor);
            return Ok(true);
        }
        let result = async {
            let (editor, mut ready, reused) = self.ensure(owner, &snapshot.file_name).await?;
            tokio::time::timeout(OPEN_TIMEOUT, ready.wait_for(|ready| *ready))
                .await
                .map_err(|_| "Timed out waiting for editor receiver")?
                .map_err(|_| "Editor window is gone")?;
            if !self
                .state
                .lock()
                .unwrap()
                .tabs
                .get(&snapshot.editor_id)
                .is_some_and(|tab| tab.owner == owner.label())
            {
                return Err("Source window is gone".into());
            }
            let reply = self
                .call(
                    owner.app_handle(),
                    editor.label(),
                    "netcatty:editor-open",
                    ReplyKind::Open,
                    json!(snapshot),
                    OPEN_TIMEOUT,
                )
                .await?;
            reply_ok(&reply, "Editor did not accept the file")?;
            Ok::<_, String>((editor, reused))
        }
        .await;
        let result = {
            let mut state = self.state.lock().unwrap();
            if let Some(tab) = state.tabs.get(&snapshot.editor_id)
                && tab.owner == owner.label()
            {
                tab.opened.send_replace(Some(result.is_ok()));
                if result.is_err() {
                    state.tabs.shift_remove(&snapshot.editor_id);
                }
                result
            } else {
                Err("Source or editor window is gone".into())
            }
        };
        if result.is_err() {
            let empty_editor = {
                let mut state = self.state.lock().unwrap();
                if state.tabs.is_empty() {
                    state
                        .editor
                        .as_mut()
                        .filter(|editor| !editor.native_close)
                        .map(|editor| {
                            editor.native_close = true;
                            editor.label.clone()
                        })
                } else {
                    None
                }
            };
            if let Some(label) = empty_editor
                && let Some(editor) = owner.app_handle().get_webview_window(&label)
            {
                let _ = editor.destroy();
            }
        }
        let (editor, reused) = result?;
        show(&editor);
        Ok(reused)
    }

    fn owner(&self, requester: &WebviewWindow, id: &str) -> Result<String, String> {
        let state = self.state.lock().unwrap();
        let tab = state.tabs.get(id).ok_or("Editor tab is closed")?;
        if *tab.opened.borrow() != Some(true)
            || (tab.owner != requester.label()
                && !state
                    .editor
                    .as_ref()
                    .is_some_and(|editor| editor.label == requester.label()))
        {
            return Err("Editor tab is unavailable in this window".into());
        }
        Ok(tab.owner.clone())
    }

    fn editor(&self, app: &AppHandle) -> Option<WebviewWindow> {
        let label = self.state.lock().unwrap().editor.as_ref()?.label.clone();
        app.get_webview_window(&label)
    }

    fn remove_tabs(
        &self,
        app: &AppHandle,
        ids: &[String],
        expected_owner: Option<&str>,
        notify: bool,
    ) {
        let mut groups: HashMap<String, Vec<String>> = HashMap::new();
        let mut state = self.state.lock().unwrap();
        for id in ids {
            if state
                .tabs
                .get(id)
                .is_some_and(|tab| expected_owner.is_none_or(|owner| tab.owner == owner))
                && let Some(tab) = state.tabs.shift_remove(id)
                && notify
                && *tab.opened.borrow() == Some(true)
            {
                groups.entry(tab.owner).or_default().push(id.clone());
            }
        }
        drop(state);
        for (owner, ids) in groups {
            let _ = app.emit_to(
                owner.as_str(),
                "netcatty:editor-closed",
                json!({"editorIds": ids}),
            );
        }
    }

    async fn close_tabs(
        &self,
        app: &AppHandle,
        owner: Option<&str>,
        ids: Vec<String>,
        force: bool,
    ) -> Result<(bool, Vec<String>), String> {
        let _closing = self.close.lock().await;
        let opening: Vec<_> = {
            let state = self.state.lock().unwrap();
            ids.iter()
                .filter_map(|id| {
                    let tab = state.tabs.get(id)?;
                    owner
                        .is_none_or(|owner| tab.owner == owner)
                        .then(|| (id.clone(), tab.opened.subscribe()))
                })
                .collect()
        };
        let mut ids = Vec::new();
        for (id, mut accepted) in opening {
            match tokio::time::timeout(
                OPEN_TIMEOUT + OPEN_TIMEOUT,
                accepted.wait_for(Option::is_some),
            )
            .await
            {
                Ok(Ok(opened)) if *opened == Some(true) => ids.push(id),
                _ if force => {}
                _ => return Err("Editor transfer did not complete".into()),
            }
        }
        if ids.is_empty() {
            return Ok((false, ids));
        }
        let Some(editor) = self.editor(app) else {
            return Ok((false, ids));
        };
        if !force {
            show(&editor);
        }
        let reply = self
            .call(
                app,
                editor.label(),
                "netcatty:editor-close-request",
                ReplyKind::Close,
                json!({"editorIds": ids, "force": force}),
                if force { ACTION_TIMEOUT } else { CLOSE_TIMEOUT },
            )
            .await;
        let (cancelled, closed) = match reply {
            Ok(reply) => (
                reply["cancelled"].as_bool().unwrap_or(true),
                string_ids(&reply["closedIds"])
                    .into_iter()
                    .filter(|id| ids.contains(id))
                    .collect(),
            ),
            Err(_) if force => {
                let _ = editor.emit_to(
                    editor.label(),
                    "netcatty:editor-close-request",
                    json!({"editorIds": ids, "force": true, "requestId": Uuid::new_v4()}),
                );
                (false, ids)
            }
            Err(error) => return Err(error),
        };
        self.remove_tabs(app, &closed, owner, true);
        Ok((cancelled, closed))
    }

    pub fn window_closed(&self, app: &AppHandle, label: &str) {
        let (editor_closed, ids) = {
            let mut state = self.state.lock().unwrap();
            state.requests.retain(|_, request| request.target != label);
            state.closing_sources.remove(label);
            let editor_closed = state
                .editor
                .as_ref()
                .is_some_and(|editor| editor.label == label);
            if editor_closed {
                state.editor = None;
            }
            let ids = state
                .tabs
                .iter()
                .filter(|(_, tab)| editor_closed || tab.owner == label)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            (editor_closed, ids)
        };
        if editor_closed {
            self.remove_tabs(app, &ids, None, true);
        } else if !ids.is_empty() {
            self.remove_tabs(app, &ids, Some(label), false);
            if let Some(editor) = self.editor(app) {
                let _ = editor.emit_to(
                    editor.label(),
                    "netcatty:editor-close-request",
                    json!({"editorIds": ids, "force": true, "requestId": Uuid::new_v4()}),
                );
            }
        }
    }

    pub async fn permit_owner_close(&self, app: &AppHandle, label: &str) -> bool {
        let ids = {
            let mut state = self.state.lock().unwrap();
            state.closing_sources.insert(label.into());
            state
                .tabs
                .iter()
                .filter(|(_, tab)| tab.owner == label)
                .map(|(id, _)| id.clone())
                .collect()
        };
        let mut allowed = self
            .close_tabs(app, Some(label), ids, false)
            .await
            .is_ok_and(|(cancelled, _)| !cancelled);
        if allowed && (label == "main" || label.starts_with("session-window-")) {
            let deadline = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                + DIRTY_TIMEOUT;
            allowed = self
                .call(
                    app,
                    label,
                    "netcatty:query-dirty-editors",
                    ReplyKind::Dirty,
                    json!({"deadline": deadline.as_millis()}),
                    DIRTY_TIMEOUT,
                )
                .await
                .is_ok_and(|reply| reply["hasDirty"].as_bool() == Some(false));
        }
        if !allowed {
            self.state.lock().unwrap().closing_sources.remove(label);
        }
        allowed
    }
}

fn show(window: &WebviewWindow) {
    let _ = window.show().and_then(|()| window.set_focus());
}

fn reply_ok(reply: &Value, fallback: &str) -> Result<(), String> {
    if reply["ok"].as_bool() == Some(true) {
        Ok(())
    } else {
        Err(reply["error"].as_str().unwrap_or(fallback).into())
    }
}

fn string_ids(value: &Value) -> Vec<String> {
    value
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

fn native_close(app: AppHandle, label: String) {
    let ids = {
        let registry = app.state::<EditorWindows>();
        let mut state = registry.state.lock().unwrap();
        let Some(editor) = state
            .editor
            .as_mut()
            .filter(|editor| editor.label == label && !editor.native_close)
        else {
            return;
        };
        editor.native_close = true;
        state.tabs.keys().cloned().collect()
    };
    tauri::async_runtime::spawn(async move {
        let registry = app.state::<EditorWindows>();
        if registry
            .close_tabs(&app, None, ids, false)
            .await
            .is_ok_and(|(cancelled, _)| !cancelled)
        {
            if let Some(window) = app.get_webview_window(&label) {
                let _ = window.destroy();
            }
        } else if let Some(editor) = registry
            .state
            .lock()
            .unwrap()
            .editor
            .as_mut()
            .filter(|editor| editor.label == label)
        {
            editor.native_close = false;
        }
    });
}

#[tauri::command]
pub async fn open_editor_window(
    window: WebviewWindow,
    snapshot: Snapshot,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let reused = window
        .state::<EditorWindows>()
        .open(&window, snapshot.checked(true)?)
        .await?;
    Ok(json!({"success": true, "reused": reused}))
}

#[tauri::command]
pub fn editor_window_ready(window: WebviewWindow) {
    if let Some(editor) = window
        .state::<EditorWindows>()
        .state
        .lock()
        .unwrap()
        .editor
        .as_ref()
        .filter(|editor| editor.label == window.label())
    {
        editor.ready.send_replace(true);
    }
}

#[tauri::command]
pub fn editor_window_reply(window: WebviewWindow, kind: ReplyKind, payload: Value) {
    window
        .state::<EditorWindows>()
        .accept_reply(window.label(), kind, payload);
}

#[tauri::command]
pub fn focus_editor_window(window: WebviewWindow, editor_id: String) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let registry = window.state::<EditorWindows>();
    registry.owner(&window, &editor_id)?;
    let editor = registry
        .editor(window.app_handle())
        .ok_or("Editor window is not open")?;
    editor
        .emit_to(
            editor.label(),
            "netcatty:editor-activate",
            json!({"editorId": editor_id}),
        )
        .map_err(|error| error.to_string())?;
    show(&editor);
    Ok(json!({"success": true}))
}

#[tauri::command]
pub async fn close_editor_window_tabs(window: WebviewWindow, request: CloseRequest) -> Value {
    let result = window
        .state::<EditorWindows>()
        .close_tabs(
            window.app_handle(),
            Some(window.label()),
            request.editor_ids,
            request.force,
        )
        .await;
    match result {
        Ok((cancelled, ids)) => json!({"success": true, "cancelled": cancelled, "closedIds": ids}),
        Err(error) => json!({"success": false, "cancelled": true, "closedIds": [], "error": error}),
    }
}

#[tauri::command]
pub async fn save_editor_window_tab(
    window: WebviewWindow,
    snapshot: Snapshot,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let snapshot = snapshot.checked(false)?;
    let app = window.app_handle();
    let registry = window.state::<EditorWindows>();
    let owner = registry.owner(&window, &snapshot.editor_id)?;
    let result = registry.call(app, &owner, "netcatty:editor-save-request", ReplyKind::Save, json!({
        "editorId": snapshot.editor_id, "sessionId": snapshot.session_id, "sftpTabId": snapshot.sftp_tab_id,
        "hostId": snapshot.host_id, "remotePath": snapshot.remote_path, "content": snapshot.content,
    }), SAVE_TIMEOUT).await?;
    reply_ok(&result, "Save failed")?;
    let replacement = result["liveConnectionId"]
        .as_str()
        .filter(|id| !id.is_empty());
    if let Some(id) = replacement
        && let Some(editor) = registry.editor(app)
    {
        let _ = editor.emit_to(
            editor.label(),
            "netcatty:editor-remap",
            json!({
                "fromSessionId": snapshot.session_id, "toSessionId": id
            }),
        );
    }
    Ok(json!({"ok": true, "liveConnectionId": replacement}))
}

#[tauri::command]
pub async fn dock_editor_window_tab(
    window: WebviewWindow,
    snapshot: Snapshot,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let snapshot = snapshot.checked(true)?;
    let registry = window.state::<EditorWindows>();
    let _closing = registry.close.lock().await;
    if !registry
        .editor(window.app_handle())
        .is_some_and(|editor| editor.label() == window.label())
    {
        return Err("Only the editor window can dock its tabs".into());
    }
    let owner = registry.owner(&window, &snapshot.editor_id)?;
    let app = window.app_handle();
    let response = registry
        .call(
            app,
            &owner,
            "netcatty:editor-dock-request",
            ReplyKind::Dock,
            json!(snapshot),
            ACTION_TIMEOUT,
        )
        .await?;
    reply_ok(&response, "Failed to dock editor tab")?;
    registry.remove_tabs(app, &[snapshot.editor_id], Some(&owner), false);
    Ok(json!({"success": true}))
}

#[tauri::command]
pub fn editor_window_dirty(window: WebviewWindow, editor_id: String, dirty: bool) {
    if let Ok(owner) = window.state::<EditorWindows>().owner(&window, &editor_id)
        && owner != window.label()
    {
        let _ = window.app_handle().emit_to(
            owner.as_str(),
            "netcatty:editor-dirty",
            json!({"editorId": editor_id, "dirty": dirty}),
        );
    }
}

#[tauri::command]
pub fn editor_window_tabs_closed(window: WebviewWindow, editor_ids: Vec<String>) {
    let registry = window.state::<EditorWindows>();
    if registry
        .editor(window.app_handle())
        .is_some_and(|editor| editor.label() == window.label())
    {
        registry.remove_tabs(window.app_handle(), &editor_ids, None, true);
    }
}

#[tauri::command]
pub fn editor_window_remap(window: WebviewWindow, remap: Remap) {
    if remap.from_session_id.is_empty()
        || remap.to_session_id.is_empty()
        || remap.from_session_id == remap.to_session_id
    {
        return;
    }
    let registry = window.state::<EditorWindows>();
    if registry
        .state
        .lock()
        .unwrap()
        .tabs
        .values()
        .any(|tab| tab.owner == window.label())
        && let Some(editor) = registry.editor(window.app_handle())
    {
        let _ = editor.emit_to(editor.label(), "netcatty:editor-remap", &remap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transfer_acknowledgement_blocks_close_and_late_response_cannot_authorize_retry() {
        let windows = EditorWindows::default();
        let (first, reply) = windows.register_request("main", ReplyKind::Dirty);
        windows.accept_reply(
            "main",
            ReplyKind::Dirty,
            json!({
                "requestId":first, "pending":true, "hasDirty":true, "reason":"transfers"
            }),
        );
        assert!(
            windows
                .wait_for_reply(first, reply, Duration::ZERO)
                .await
                .is_err()
        );
        assert!(windows.state.lock().unwrap().requests.is_empty());

        let (next, mut result) = windows.register_request("main", ReplyKind::Dirty);
        for (label, kind, id) in [
            ("main", ReplyKind::Dirty, first),
            ("settings", ReplyKind::Dirty, next),
            ("main", ReplyKind::Save, next),
        ] {
            windows.accept_reply(label, kind, json!({"requestId":id, "hasDirty":false}));
            assert_eq!(result.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        }
        windows.accept_reply(
            "main",
            ReplyKind::Dirty,
            json!({"requestId":next,"hasDirty":true}),
        );
        assert_eq!(
            windows
                .wait_for_reply(next, result, DIRTY_TIMEOUT)
                .await
                .unwrap()["hasDirty"],
            true
        );
    }

    #[tokio::test]
    async fn only_silent_dirty_checks_use_the_upstream_timeout_fallback() {
        let windows = EditorWindows::default();
        assert_eq!(DIRTY_TIMEOUT, Duration::from_secs(5));
        let (id, rx) = windows.register_request("main", ReplyKind::Dirty);
        assert_eq!(
            windows
                .wait_for_reply(id, rx, Duration::ZERO)
                .await
                .unwrap()["hasDirty"],
            false
        );
        let (id, rx) = windows.register_request("main", ReplyKind::Save);
        assert!(
            windows
                .wait_for_reply(id, rx, Duration::ZERO)
                .await
                .is_err()
        );
        let (id, rx) = windows.register_request("session-window-2", ReplyKind::Dirty);
        windows.accept_reply(
            "session-window-2",
            ReplyKind::Dirty,
            json!({"requestId":id,"pending":true,"hasDirty":true}),
        );
        windows.accept_reply(
            "session-window-2",
            ReplyKind::Dirty,
            json!({"requestId":id,"hasDirty":false}),
        );
        assert_eq!(
            windows.wait_for_reply(id, rx, DIRTY_TIMEOUT).await.unwrap()["hasDirty"],
            false
        );
        assert!(windows.state.lock().unwrap().requests.is_empty());
    }
}
