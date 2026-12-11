use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, UserAttentionType};
use tokio::{sync::oneshot, time::timeout};

use crate::app_lock::AppLock;

use super::CHAT_ID;

const REQUEST: &str = "netcatty:ai:mcp:approval-request";
const CLEARED: &str = "netcatty:ai:mcp:approval-cleared";
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(110);
const MAX_PENDING: usize = 32;
const TERMINAL_REVIEW_ID: &str = "__terminal_review__";

#[derive(Default)]
pub(crate) struct ApprovalAttention(Mutex<AttentionState>);

#[derive(Default)]
struct AttentionState {
    mode: AlertMode,
    pending: usize,
    requested: bool,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum AlertMode {
    Off,
    Always,
    #[default]
    Unfocused,
}

impl ApprovalAttention {
    pub(super) fn set_mode(&self, app: &AppHandle, mode: Option<&str>) -> Value {
        let mode = match mode {
            Some("off") => AlertMode::Off,
            Some("always") => AlertMode::Always,
            _ => AlertMode::Unfocused,
        };
        self.0.lock().unwrap().mode = mode;
        Self::refresh(app, false);
        json!({"mode":match mode {
            AlertMode::Off => "off",
            AlertMode::Always => "always",
            AlertMode::Unfocused => "unfocused",
        }})
    }

    pub(crate) fn focus_gained(app: &AppHandle) {
        Self::refresh(app, true);
    }

    fn refresh(app: &AppHandle, focused: bool) {
        let current = app.clone();
        let _ = app.run_on_main_thread(move || {
            let Some(attention) = current.try_state::<Self>() else {
                return;
            };
            let app_focused = focused
                || current
                    .webview_windows()
                    .values()
                    .any(|window| window.is_focused().unwrap_or(false));
            let mut state = attention.0.lock().unwrap();
            let request = state.pending > 0 && state.mode != AlertMode::Off && !app_focused;
            if state.requested != request
                && let Some(main) = current.get_webview_window("main")
                && main
                    .request_user_attention(request.then_some(UserAttentionType::Critical))
                    .is_ok()
            {
                state.requested = request;
            }
        });
    }
}

#[derive(Default)]
pub(super) struct Approvals(Mutex<HashMap<String, oneshot::Sender<bool>>>);

#[derive(Default)]
pub(crate) struct TerminalApprovals(Approvals);

impl TerminalApprovals {
    pub(crate) async fn confirm(
        &self,
        app: &AppHandle,
        arguments: &Value,
        target: Value,
    ) -> Result<(), String> {
        self.0
            .confirm_in_chat(
                app,
                TERMINAL_REVIEW_ID,
                "terminal_execute",
                arguments,
                target,
            )
            .await
    }

    pub(super) fn answer(&self, id: &str, review: bool, approved: bool) -> bool {
        if review {
            self.0.pending(id)
        } else {
            self.0.respond(id, approved)
        }
    }
}

impl Approvals {
    pub(super) async fn confirm(
        &self,
        app: &AppHandle,
        tool: &str,
        arguments: &Value,
        target: Value,
    ) -> Result<(), String> {
        self.confirm_in_chat(app, CHAT_ID, tool, arguments, target)
            .await
    }

    async fn confirm_in_chat(
        &self,
        app: &AppHandle,
        chat: &str,
        tool: &str,
        arguments: &Value,
        target: Value,
    ) -> Result<(), String> {
        app.state::<AppLock>().require_unlocked()?;
        let id = format!("mcp_approval_{}", uuid::Uuid::new_v4());
        let (send, reply) = oneshot::channel();
        {
            let mut current = self.0.lock().unwrap();
            if current.len() >= MAX_PENDING {
                return Err("Too many pending tool approvals".into());
            }
            current.insert(id.clone(), send);
        }
        let _pending = Pending {
            approvals: self,
            app,
            id: &id,
        };
        app.state::<ApprovalAttention>().0.lock().unwrap().pending += 1;
        if !publish(
            app,
            REQUEST,
            json!({"approvalId":id,"toolName":tool,"args":arguments,
            "chatSessionId":chat,"target":target,"allowSession":false}),
        ) {
            return Err("The tool approval window is unavailable".into());
        }
        ApprovalAttention::refresh(app, false);
        if !matches!(timeout(APPROVAL_TIMEOUT, reply).await, Ok(Ok(true))) {
            return Err("Tool approval was denied, expired or cancelled".into());
        }
        app.state::<AppLock>().require_unlocked()
    }

    pub(super) fn respond(&self, id: &str, approved: bool) -> bool {
        self.0
            .lock()
            .unwrap()
            .remove(id)
            .is_some_and(|send| send.send(approved).is_ok())
    }

    pub(super) fn pending(&self, id: &str) -> bool {
        self.0.lock().unwrap().contains_key(id)
    }
}

struct Pending<'a> {
    approvals: &'a Approvals,
    app: &'a AppHandle,
    id: &'a str,
}

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.approvals.0.lock().unwrap().remove(self.id);
        self.app
            .state::<ApprovalAttention>()
            .0
            .lock()
            .unwrap()
            .pending -= 1;
        ApprovalAttention::refresh(self.app, false);
        publish(self.app, CLEARED, json!({"approvalIds":[self.id]}));
    }
}

fn publish(app: &AppHandle, event: &str, payload: Value) -> bool {
    let mut sent = false;
    for label in ["main", "settings"] {
        if app.get_webview_window(label).is_some() {
            sent |= app.emit_to(label, event, &payload).is_ok();
        }
    }
    sent
}
