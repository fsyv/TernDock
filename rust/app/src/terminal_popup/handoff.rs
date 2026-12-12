use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{
    AppHandle, Emitter, Manager, WebviewWindow,
    ipc::{Channel, JavaScriptChannelId},
};
use tokio::{
    sync::{oneshot, watch},
    time::timeout,
};
use uuid::Uuid;

use super::{Popups, TerminalPopups};
use crate::{
    app_lock::AppLock,
    log_shutdown,
    terminal::{TerminalEvent, flow::OutputFlow},
};

const SNAPSHOT_EVENT: &str = "netcatty:terminal:snapshot-request";
#[cfg(any(windows, target_os = "macos"))]
pub(crate) const VAULT_AGENT_EVENT: &str = "netcatty:ai:vault-agent:request";
const APPLY_EVENT: &str = "netcatty:terminal:apply-snapshot";
const PREPARE_CLOSE_EVENT: &str = "netcatty:terminal-popup:prepare-close";
const ATTACH_CLOSED_EVENT: &str = "netcatty:terminal-popup:attach-closed";
const RESTORE_OUTPUT_EVENT: &str = "netcatty:terminal-popup:restore-output";
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) struct Attachment {
    pub session: String,
    pub grant: Uuid,
    pub home: String,
    pub moved: bool,
    pub flow: Arc<OutputFlow>,
    snapshot_taken: AtomicBool,
    preparing_close: AtomicBool,
    prepared_close: AtomicBool,
    outcome: watch::Sender<Option<Result<(), String>>>,
}

impl Attachment {
    pub(super) fn new(session: String, home: String, moved: bool, flow: Arc<OutputFlow>) -> Self {
        Self {
            session,
            grant: Uuid::new_v4(),
            home,
            moved,
            flow,
            snapshot_taken: AtomicBool::new(false),
            preparing_close: AtomicBool::new(false),
            prepared_close: AtomicBool::new(false),
            outcome: watch::channel(None).0,
        }
    }

    fn settle(&self, result: Result<(), String>) {
        self.outcome.send_if_modified(|settled| {
            if settled.is_some() {
                return false;
            }
            *settled = Some(result);
            true
        });
    }

    pub(super) async fn ready(&self) -> Result<(), String> {
        let mut outcome = self.outcome.subscribe();
        let result = timeout(Duration::from_secs(10), outcome.wait_for(Option::is_some))
            .await
            .map_err(|_| "Timed out waiting for terminal popup to attach")?
            .map_err(|_| "Terminal popup closed before attaching")?;
        result.clone().unwrap()
    }

    pub(super) fn handle_close(self: &Arc<Self>, app: &AppHandle, label: &str) {
        if !self.flow.attached_to(label)
            || self.prepared_close.load(Ordering::Acquire)
            || app.get_webview_window(&self.home).is_none()
        {
            log_shutdown::close_after_log_shutdown(app.clone(), label.into());
            return;
        }
        if self.preparing_close.swap(true, Ordering::AcqRel) {
            return;
        }
        let _ = app.emit_to(
            label,
            PREPARE_CLOSE_EVENT,
            json!({ "sessionId": self.session, "authorization": self.grant }),
        );
        let app = app.clone();
        let label = label.to_owned();
        let attach = Arc::clone(self);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(RESPONSE_TIMEOUT).await;
            if !attach.prepared_close.load(Ordering::Acquire) {
                log_shutdown::close_after_log_shutdown(app, label);
            }
        });
    }
}

pub(super) struct Restoration {
    label: String,
    pub(super) attachment: Arc<Attachment>,
}

impl Popups {
    fn retry_restoration(
        &mut self,
        app: &AppHandle,
        home: &str,
        session: &str,
        grant: Option<Uuid>,
        output: Option<Channel<TerminalEvent>>,
    ) -> bool {
        let Some(restore) = self.restoring.get(session).filter(|restore| {
            restore.attachment.home == home && grant.is_none_or(|id| restore.attachment.grant == id)
        }) else {
            return true;
        };
        if self.windows.values().any(|popup| {
            popup
                .attach
                .as_ref()
                .is_some_and(|attachment| attachment.session == session)
        }) {
            // A replacement popup may be acquiring the same terminal.
            return false;
        }
        if let Some(home_window) = app.get_webview_window(home) {
            let requesting_channel = output.is_none();
            if restore
                .attachment
                .flow
                .restore(&restore.label, true, output)
                .is_err()
            {
                if requesting_channel {
                    let _ = home_window.emit_to(
                        home,
                        RESTORE_OUTPUT_EVENT,
                        json!({
                            "sessionId":session,"authorization":restore.attachment.grant
                        }),
                    );
                }
                return false;
            }
            if home_window
                .emit_to(home, ATTACH_CLOSED_EVENT, json!({"sessionId":session}))
                .is_err()
            {
                return false;
            }
        }
        self.restoring.remove(session);
        true
    }
}

pub(super) fn popup_destroyed(app: &AppHandle, label: &str) {
    let registry = app.state::<TerminalPopups>();
    let Ok(mut popups) = registry.0.lock() else {
        return;
    };
    let Some(attachment) = popups.windows.remove(label).and_then(|popup| popup.attach) else {
        return;
    };
    attachment.settle(Err("Terminal popup closed before attaching".into()));
    if app.get_webview_window(&attachment.home).is_none() {
        // With the home gone, keep the route on the popup until its lifetime cleanup.
        return;
    }
    let session = attachment.session.clone();
    let home = attachment.home.clone();
    let grant = attachment.grant;
    popups.restoring.insert(
        session.clone(),
        Restoration {
            label: label.into(),
            attachment,
        },
    );
    if popups.retry_restoration(app, &home, &session, Some(grant), None) {
        return;
    }
    drop(popups);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        for delay in [150, 300, 600, 1200] {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            let registry = app.state::<TerminalPopups>();
            if registry.0.lock().map_or(true, |mut popups| {
                popups.retry_restoration(&app, &home, &session, Some(grant), None)
            }) {
                break;
            }
        }
    });
}

#[derive(Default)]
pub(super) struct Replies(Mutex<HashMap<Uuid, PendingReply>>);

struct PendingReply {
    owner: String,
    reply: oneshot::Sender<Value>,
}

struct Pending<'a> {
    id: Uuid,
    replies: &'a Replies,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        if let Ok(mut requests) = self.replies.0.lock() {
            requests.remove(&self.id);
        }
    }
}

impl Replies {
    async fn exchange(
        &self,
        app: &AppHandle,
        owner: &str,
        event: &str,
        mut payload: Value,
        response_timeout: Duration,
    ) -> Result<Value, String> {
        if app.get_webview_window(owner).is_none() {
            return Err("The source terminal window has closed".into());
        }
        let id = Uuid::new_v4();
        let (reply, received) = oneshot::channel();
        self.0.lock().map_err(|error| error.to_string())?.insert(
            id,
            PendingReply {
                owner: owner.into(),
                reply,
            },
        );
        let _pending = Pending { id, replies: self };
        payload["requestId"] = json!(id);
        app.emit_to(owner, event, payload)
            .map_err(|error| error.to_string())?;
        timeout(response_timeout, received)
            .await
            .map_err(|_| "Timed out waiting for terminal snapshot")?
            .map_err(|_| "Terminal snapshot window closed".into())
    }

    pub(super) fn drop_window(&self, owner: &str) {
        if let Ok(mut requests) = self.0.lock() {
            requests.retain(|_, pending| pending.owner != owner);
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn renderer_request(
    app: &AppHandle,
    owner: &str,
    operation: &str,
    params: Value,
) -> Result<Value, String> {
    let state = app.state::<TerminalPopups>();
    let deadline = if matches!(operation, "portforward.start" | "remoteDesktop.act") {
        Duration::from_secs(75)
    } else {
        Duration::from_secs(15)
    };
    let result = state
        .1
        .exchange(
            app,
            owner,
            VAULT_AGENT_EVENT,
            json!({"op":operation,"params":params}),
            deadline,
        )
        .await?;
    let limit = if operation == "remoteDesktop.readScreen" {
        4
    } else {
        2
    } * 1024
        * 1024;
    if !result.is_object() || result.to_string().len() > limit {
        return Err("Renderer response is invalid or too large".into());
    }
    Ok(result)
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    Snapshot,
    Apply {
        snapshot: String,
        context: serde_json::Map<String, Value>,
    },
    Restore,
    ClosePrepared,
    DisplayReady,
    RestoreOutput {
        output: JavaScriptChannelId,
    },
    Ready,
    Failed {
        error: Option<String>,
    },
    Replay,
}

#[tauri::command]
pub async fn terminal_handoff(
    window: WebviewWindow,
    session_id: String,
    authorization: Option<Uuid>,
    request: Request,
) -> Value {
    run(&window, &session_id, authorization, request)
        .await
        .unwrap_or_else(|error| json!({ "success": false, "error": error }))
}

async fn run(
    window: &WebviewWindow,
    session: &str,
    authorization: Option<Uuid>,
    request: Request,
) -> Result<Value, String> {
    let app = window.app_handle();
    let registry = app.state::<TerminalPopups>();
    let label = window.label();
    if matches!(request, Request::Replay) {
        let data = registry
            .home_attachment(label, session)
            .map(|attach| attach.flow.replay())
            .unwrap_or_default();
        return Ok(json!({ "success": true, "data": data }));
    }
    if matches!(request, Request::DisplayReady) {
        let success = registry
            .0
            .lock()
            .is_ok_and(|mut popups| popups.retry_restoration(app, label, session, None, None));
        return Ok(json!({"success":success}));
    }
    if let Request::RestoreOutput { output } = request {
        let grant = authorization.ok_or("Missing terminal restoration authorization")?;
        let output = output.channel_on(window.as_ref().clone());
        let restored = registry.0.lock().is_ok_and(|mut popups| {
            popups.retry_restoration(app, label, session, Some(grant), Some(output))
        });
        return Ok(json!({"success":restored}));
    }
    let attach = registry
        .attachment(label, session)
        .filter(|attach| Some(attach.grant) == authorization)
        .ok_or("Unauthorized terminal handoff request")?;
    match request {
        Request::Snapshot => {
            window.state::<AppLock>().require_unlocked()?;
            if !attach.flow.paused_for(label) {
                return Err("The popup has no terminal output pause lease".into());
            }
            let mut result = registry
                .1
                .exchange(
                    app,
                    &attach.home,
                    SNAPSHOT_EVENT,
                    json!({"sessionId": session}),
                    RESPONSE_TIMEOUT,
                )
                .await?;
            if result["snapshot"].is_string() {
                attach.snapshot_taken.store(true, Ordering::Release);
                result["pendingReplay"] = json!(attach.flow.replay());
                result["success"] = json!(true);
            }
            Ok(result)
        }
        Request::Apply {
            snapshot,
            mut context,
        } => {
            if !attach.flow.attached_to(label) {
                return Err("Terminal popup no longer owns the display".into());
            }
            if !attach.flow.paused_for(label) {
                return Err("The popup has no terminal output pause lease".into());
            }
            if app.get_webview_window(&attach.home).is_none() {
                return Ok(json!({ "success": true }));
            }
            context.insert("sessionId".into(), json!(session));
            context.insert("snapshot".into(), json!(snapshot));
            let response = registry
                .1
                .exchange(
                    app,
                    &attach.home,
                    APPLY_EVENT,
                    Value::Object(context),
                    RESPONSE_TIMEOUT,
                )
                .await?;
            if response["success"].as_bool() == Some(true) {
                attach.flow.clear_replay(label);
            }
            Ok(response)
        }
        Request::Restore => {
            if app.get_webview_window(&attach.home).is_some() {
                attach.flow.restore(label, false, None)?;
            }
            Ok(json!({ "success": true }))
        }
        Request::ClosePrepared => {
            attach.prepared_close.store(true, Ordering::Release);
            Ok(json!({ "success": true }))
        }
        Request::Ready => {
            if !attach.flow.attached_to(label) {
                return Err("Terminal popup did not acquire the display".into());
            }
            attach.settle(Ok(()));
            Ok(json!({ "success": true }))
        }
        Request::Failed { error } => {
            attach.settle(Err(
                error.unwrap_or_else(|| "Terminal popup did not attach".into())
            ));
            Ok(json!({ "success": true }))
        }
        Request::Replay | Request::DisplayReady | Request::RestoreOutput { .. } => unreachable!(),
    }
}

#[tauri::command]
pub fn terminal_rebind(
    window: WebviewWindow,
    session_id: &str,
    authorization: Uuid,
    output: Channel<TerminalEvent>,
) -> Value {
    let result = (|| {
        window.state::<AppLock>().require_unlocked()?;
        let registry = window.state::<TerminalPopups>();
        let mut popups = registry.0.lock().map_err(|error| error.to_string())?;
        let attach = popups
            .windows
            .get(window.label())
            .and_then(|popup| popup.attach.clone())
            .filter(|attach| attach.session == session_id)
            .filter(|attach| attach.grant == authorization)
            .ok_or("Unauthorized terminal handoff request")?;
        if !attach.snapshot_taken.load(Ordering::Acquire)
            || window
                .app_handle()
                .get_webview_window(&attach.home)
                .is_none()
        {
            return Err("The source terminal snapshot is unavailable".into());
        }
        attach.flow.rebind(window.label(), output, attach.moved)?;
        popups.restoring.remove(session_id);
        Ok(json!({ "success": true, "command": attach.flow.protocol() }))
    })();
    result.unwrap_or_else(|error: String| json!({ "success": false, "error": error }))
}

#[tauri::command]
pub fn terminal_snapshot_reply(window: WebviewWindow, request_id: Uuid, response: Value) {
    let state = window.state::<TerminalPopups>();
    let pending = state.1.0.lock().ok().and_then(|mut requests| {
        if requests.get(&request_id)?.owner != window.label() {
            return None;
        }
        requests.remove(&request_id)
    });
    if let Some(pending) = pending {
        let _ = pending.reply.send(response);
    }
}
