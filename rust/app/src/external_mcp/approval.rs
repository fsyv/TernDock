use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::oneshot, time::timeout};

use crate::app_lock::AppLock;

use super::CHAT_ID;

const REQUEST: &str = "netcatty:ai:mcp:approval-request";
const CLEARED: &str = "netcatty:ai:mcp:approval-cleared";
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(110);
const MAX_PENDING: usize = 32;

#[derive(Default)]
pub(super) struct Approvals(Mutex<HashMap<String, oneshot::Sender<bool>>>);

impl Approvals {
    pub(super) async fn confirm(
        &self,
        app: &AppHandle,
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
                return Err("Too many pending External MCP approvals".into());
            }
            current.insert(id.clone(), send);
        }
        let _pending = Pending {
            approvals: self,
            app,
            id: &id,
        };
        if !publish(
            app,
            REQUEST,
            json!({"approvalId":id,"toolName":tool,"args":arguments,
            "chatSessionId":CHAT_ID,"target":target,"allowSession":false}),
        ) {
            return Err("The External MCP approval window is unavailable".into());
        }
        if !matches!(timeout(APPROVAL_TIMEOUT, reply).await, Ok(Ok(true))) {
            return Err("External MCP approval was denied, expired or cancelled".into());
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
