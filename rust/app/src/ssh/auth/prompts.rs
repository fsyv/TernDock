use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;

use super::AuthUi;
use crate::ssh::SshSessions;
use crate::terminal::TerminalEvent;

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Keyboard(usize),
    Passphrase,
}

pub(super) enum Reply {
    Answers(Vec<String>),
    Passphrase(String),
    Skip,
    Cancel,
}

#[derive(Default)]
pub(in crate::ssh) struct Requests(Mutex<HashMap<String, Pending>>);

struct Pending {
    owner: String,
    kind: Kind,
    send: oneshot::Sender<Reply>,
}

impl Requests {
    pub(in crate::ssh) fn remove_window(&self, owner: &str) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, request| request.owner != owner);
    }
}

struct Registration<'ui, 'window> {
    ui: &'ui AuthUi<'window>,
    id: String,
    kind: Kind,
    expired: bool,
}

impl Drop for Registration<'_, '_> {
    fn drop(&mut self) {
        let state = self.ui.window.state::<SshSessions>();
        let removed = state
            .auth_prompts
            .0
            .lock()
            .unwrap()
            .remove(&self.id)
            .is_some();
        if !removed {
            return;
        }
        let request = json!({
            "requestId": self.id,
            "sessionId": self.ui.options.session_id,
            "bootEpoch": self.ui.options.boot_epoch,
            "reason": if self.expired { "timeout" } else { "connection-ended" },
        });
        let event = match self.kind {
            Kind::Keyboard(_) => TerminalEvent::KeyboardInteractiveCancelled { request },
            Kind::Passphrase if self.expired => TerminalEvent::PassphraseTimeout { request },
            Kind::Passphrase => TerminalEvent::PassphraseCancelled { request },
        };
        let _ = self.ui.output.send(event);
    }
}

pub(super) async fn request(ui: &AuthUi<'_>, kind: Kind, mut meta: Value) -> Result<Reply, String> {
    let (prefix, timeout_after) = match kind {
        Kind::Keyboard(_) => ("ki", Duration::from_secs(5 * 60)),
        Kind::Passphrase => ("pp", Duration::from_secs(2 * 60)),
    };
    let id = format!("{prefix}-{}", Uuid::new_v4());
    let (send, receive) = oneshot::channel();
    ui.window
        .state::<SshSessions>()
        .auth_prompts
        .0
        .lock()
        .unwrap()
        .insert(
            id.clone(),
            Pending {
                owner: ui.window.label().into(),
                kind,
                send,
            },
        );
    let mut registration = Registration {
        ui,
        id,
        kind,
        expired: false,
    };
    meta["requestId"] = json!(registration.id);
    meta["sessionId"] = json!(ui.options.session_id);
    meta["bootEpoch"] = json!(ui.options.boot_epoch);
    meta["hostname"] = json!(ui.options.hostname);
    let event = match kind {
        Kind::Keyboard(_) => TerminalEvent::KeyboardInteractive { request: meta },
        Kind::Passphrase => TerminalEvent::Passphrase { request: meta },
    };
    ui.output
        .send(event)
        .map_err(|_| "The SSH authentication window closed")?;
    ui.progress
        .emit("auth-attempt", Some("waiting for user input..."));
    match timeout(timeout_after, receive).await {
        Ok(Ok(reply)) => {
            ui.progress.emit("auth-attempt", Some("user responded"));
            Ok(reply)
        }
        Ok(Err(_)) => Ok(Reply::Cancel),
        Err(_) => {
            registration.expired = true;
            match kind {
                Kind::Keyboard(_) => Err("Timed out waiting for SSH authentication answers".into()),
                Kind::Passphrase => Ok(Reply::Skip),
            }
        }
    }
}

pub(super) fn respond(window: WebviewWindow, id: &str, is_passphrase: bool, reply: Reply) -> Value {
    const MAX_RESPONSE_BYTES: usize = 64 * 1024;
    let state = window.state::<SshSessions>();
    let mut requests = state.auth_prompts.0.lock().unwrap();
    let Some(prompt) = requests.get(id).filter(|pending| {
        pending.owner == window.label() && matches!(pending.kind, Kind::Passphrase) == is_passphrase
    }) else {
        return json!({ "success": false, "error": "Request not found" });
    };
    let valid = match (&prompt.kind, &reply) {
        (Kind::Keyboard(count), Reply::Answers(answers)) => {
            *count == answers.len()
                && answers
                    .iter()
                    .all(|value| value.len() <= MAX_RESPONSE_BYTES)
        }
        (Kind::Passphrase, Reply::Passphrase(phrase)) => {
            !phrase.is_empty() && phrase.len() <= MAX_RESPONSE_BYTES
        }
        (Kind::Passphrase, Reply::Skip) | (_, Reply::Cancel) => true,
        _ => false,
    };
    if !valid {
        return json!({ "success": false, "error": "Invalid authentication response" });
    }
    let prompt = requests.remove(id).unwrap();
    if prompt.send.send(reply).is_ok() {
        json!({ "success": true })
    } else {
        json!({ "success": false, "error": "Authentication request expired" })
    }
}
