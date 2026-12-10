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
use tauri::{AppHandle, Emitter, Manager, WebviewWindow, ipc::Channel};
use tokio::{
    sync::{oneshot, watch},
    time::timeout,
};
use uuid::Uuid;

use super::TerminalPopups;
use crate::{
    app_lock::AppLock,
    log_shutdown,
    terminal::{TerminalEvent, flow::OutputFlow},
};

const SNAPSHOT_EVENT: &str = "netcatty:terminal:snapshot-request";
const APPLY_EVENT: &str = "netcatty:terminal:apply-snapshot";
const PREPARE_CLOSE_EVENT: &str = "netcatty:terminal-popup:prepare-close";
const ATTACH_CLOSED_EVENT: &str = "netcatty:terminal-popup:attach-closed";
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

    pub(super) fn handle_destroyed(&self, app: &AppHandle, label: &str) {
        self.settle(Err("Terminal popup closed before attaching".into()));
        if let Some(home) = app.get_webview_window(&self.home) {
            self.flow.restore(label, true);
            let _ = home.emit_to(
                self.home.as_str(),
                ATTACH_CLOSED_EVENT,
                json!({"sessionId": self.session}),
            );
        }
        // With the home gone, keep the route on the popup until its lifetime cleanup.
    }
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
        timeout(RESPONSE_TIMEOUT, received)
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
                .exchange(app, &attach.home, APPLY_EVENT, Value::Object(context))
                .await?;
            if response["success"].as_bool() == Some(true) {
                attach.flow.clear_replay(label);
            }
            Ok(response)
        }
        Request::Restore => {
            if app.get_webview_window(&attach.home).is_some() {
                attach.flow.restore(label, false);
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
        Request::Replay => unreachable!(),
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
        let attach = window
            .state::<TerminalPopups>()
            .attachment(window.label(), session_id)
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
