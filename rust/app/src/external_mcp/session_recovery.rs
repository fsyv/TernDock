use std::{
    collections::HashMap,
    sync::{Mutex, atomic::Ordering},
    time::{Duration, Instant},
};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::{app_lock::AppLock, terminal_popup::handoff::renderer_request};

use super::{PermissionMode, Scope, Session, timestamp};

const INCIDENT_WINDOW: Duration = Duration::from_secs(120);
const CALL_WINDOW: Duration = Duration::from_secs(20);

#[derive(Default)]
pub(crate) struct Recovery(Mutex<HashMap<String, Incident>>);

#[derive(Clone, Copy)]
struct Incident {
    started: Instant,
    next_attempt: Instant,
    attempts: u8,
    running: bool,
}

impl Incident {
    fn new() -> Self {
        let now = Instant::now();
        Self {
            started: now,
            next_attempt: now,
            attempts: 0,
            running: false,
        }
    }
}

struct Reservation<'a> {
    recovery: &'a Recovery,
    id: &'a str,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(incident) = self.recovery.0.lock().unwrap().get_mut(self.id) {
            incident.running = false;
        }
    }
}

pub(super) async fn request(
    app: &AppHandle,
    scope: &Scope,
    tool: &str,
    args: &Value,
) -> Result<Value, String> {
    if scope.permission_mode() == PermissionMode::Observer {
        return Err("Terminal reconnect is unavailable in Observer mode".into());
    }
    let id = args["sessionId"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .ok_or("sessionId is required")?;
    let revision = scope.privacy_revision();
    let selected =
        selected(scope, id).ok_or("Terminal session is outside the external MCP scope")?;
    if matches!(selected.protocol.as_str(), "rdp" | "vnc" | "sunshine") {
        return Err("The selected session does not support terminal reconnect".into());
    }
    let current = || {
        let same = |session: Session| session.same_endpoint(&selected);
        if !scope.active.load(Ordering::Acquire)
            || scope.privacy_revision() != revision
            || !self::selected(scope, id).is_some_and(same)
        {
            return Err(
                "The terminal scope or External MCP settings changed during recovery".into(),
            );
        }
        app.state::<AppLock>().require_unlocked()
    };
    let params = json!({"sessionId":id});
    current()?;
    scope
        .approvals
        .confirm(
            app,
            tool,
            &params,
            json!({"sessionId":id,"hostId":"","label":selected.label,"hostname":selected.hostname}),
        )
        .await?;
    current()?;
    {
        let mut recovery = scope.recovery.0.lock().unwrap();
        let allowed = scope.sessions.lock().unwrap();
        recovery.retain(|key, _| allowed.iter().any(|session| &session.session_id == key));
    }
    let value = run(
        app,
        &scope.recovery,
        "main",
        id,
        tool == "session_recover",
        &current,
    )
    .await?;
    scope.redact(app, value).await
}

pub(crate) async fn run(
    app: &AppHandle,
    recovery: &Recovery,
    owner: &str,
    id: &str,
    recover_incident: bool,
    current: &impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    current()?;
    {
        let mut incidents = recovery.0.lock().unwrap();
        let incident = incidents.entry(id.into()).or_insert_with(Incident::new);
        if incident.running {
            return Ok(json!({"ok":true,"sessionId":id,"status":"reconnecting","started":false}));
        }
        incident.running = true;
    }
    let _reservation = Reservation { recovery, id };
    let now = Instant::now();
    let value = if recover_incident {
        recover(app, recovery, owner, id, now + CALL_WINDOW, current).await?
    } else {
        let state = inspect(app, owner, id, current).await?;
        if state["ok"] != true
            || state["stopped"] == true
            || state["busy"] == true
            || state["waitingForInput"] == true
        {
            recovery_state(id, state)
        } else if state["status"] == "connected" {
            recovery.0.lock().unwrap().remove(id);
            json!({"ok":true,"sessionId":id,"status":"connected","started":false,"shellReady":false})
        } else {
            reconnect(
                app,
                recovery,
                owner,
                id,
                now + Duration::from_secs(5),
                current,
            )
            .await?
        }
    };
    current()?;
    Ok(value)
}

fn selected(scope: &Scope, id: &str) -> Option<Session> {
    scope
        .sessions
        .lock()
        .unwrap()
        .iter()
        .find(|session| session.session_id == id)
        .cloned()
}

async fn inspect(
    app: &AppHandle,
    owner: &str,
    id: &str,
    current: &impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    current()?;
    let state = tokio::time::timeout(
        Duration::from_secs(2),
        renderer_request(
            app,
            owner,
            "session.inspectRecovery",
            json!({"sessionId":id}),
        ),
    )
    .await
    .map_err(|_| "Terminal recovery state was unavailable")??;
    current()?;
    Ok(state)
}

fn recovery_state(id: &str, mut state: Value) -> Value {
    if state["ok"] != true {
        return state;
    }
    let (status, action) = if state["stopped"] == true {
        return json!({"ok":false,"sessionId":id,"status":"stopped","code":"RECOVERY_CANCELLED",
            "error":"The user stopped this terminal connection"});
    } else if state["waitingForInput"] == true {
        ("needs_input", "user_input")
    } else if state["busy"] == true {
        ("busy", "inspect_job")
    } else if state["status"] == "connected" {
        (
            "ready",
            if state["shellReady"] == true {
                "continue_task"
            } else {
                "inspect_shell"
            },
        )
    } else {
        ("unavailable", "inspect_terminal")
    };
    state["sessionId"] = json!(id);
    state["status"] = json!(status);
    state["nextAction"] = json!(action);
    if status != "ready" {
        state["shellReady"] = json!(false);
    } else if !state["shellReady"].is_boolean() {
        state["shellReady"] = Value::Null;
    }
    state
}

async fn recover(
    app: &AppHandle,
    recovery: &Recovery,
    owner: &str,
    id: &str,
    deadline: Instant,
    current: &impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    loop {
        let state = inspect(app, owner, id, current).await?;
        if state["ok"] != true
            || state["stopped"] == true
            || state["waitingForInput"] == true
            || state["busy"] == true
        {
            return Ok(recovery_state(id, state));
        }
        match state["status"].as_str() {
            Some("connected") => {
                recovery.0.lock().unwrap().remove(id);
                return Ok(recovery_state(id, state));
            }
            Some("disconnected")
                if state["reconnecting"] != true && state["reconnectAllowed"] != true =>
            {
                return Ok(recovery_state(id, state));
            }
            Some("connecting" | "disconnected") => {}
            _ => return Err("Unknown terminal recovery state".into()),
        }
        if Instant::now() >= deadline {
            return Ok(
                json!({"ok":true,"sessionId":id,"status":"pending","shellReady":false,"nextAction":"inspect_terminal"}),
            );
        }
        if state["status"] == "disconnected" && state["reconnecting"] != true {
            let result = reconnect(app, recovery, owner, id, deadline, current).await?;
            if result["ok"] == false && result["code"] != "RECONNECT_BACKOFF" {
                return Ok(result);
            }
        }
        tokio::time::sleep(
            Duration::from_secs(1).min(deadline.saturating_duration_since(Instant::now())),
        )
        .await;
    }
}

async fn reconnect(
    app: &AppHandle,
    recovery: &Recovery,
    owner: &str,
    id: &str,
    deadline: Instant,
    current: &impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    current()?;
    let (previous, timeout) = {
        let mut incidents = recovery.0.lock().unwrap();
        let entry = incidents.get_mut(id).ok_or("Recovery was cancelled")?;
        let now = Instant::now();
        if entry.attempts >= 3 || now - entry.started >= INCIDENT_WINDOW {
            return Ok(
                json!({"ok":false,"sessionId":id,"code":"RECONNECT_LIMIT","error":"Recovery budget exhausted"}),
            );
        }
        if now < entry.next_attempt {
            return Ok(json!({"ok":false,"sessionId":id,"code":"RECONNECT_BACKOFF",
                "retryAfterMs":(entry.next_attempt - now).as_millis(),"error":"Wait before retrying this session"}));
        }
        let timeout = Duration::from_secs(5).min(deadline.saturating_duration_since(now));
        if timeout.is_zero() {
            return Ok(
                json!({"ok":false,"started":false,"code":"RECONNECT_EXPIRED","error":"Reconnect dispatch deadline expired"}),
            );
        }
        let previous = *entry;
        entry.next_attempt = now + Duration::from_secs(if entry.attempts == 0 { 2 } else { 5 });
        entry.attempts += 1;
        (previous, timeout)
    };
    let params = json!({"sessionId":id,"expiresAt":timestamp() + timeout.as_millis() as u64});
    let result = tokio::time::timeout(
        timeout,
        renderer_request(app, owner, "session.reconnect", params),
    )
    .await
    .map_err(|_| "Terminal reconnect acknowledgement timed out")??;
    current()?;
    let mut incidents = recovery.0.lock().unwrap();
    if result["status"] == "connected" {
        incidents.remove(id);
    } else if result["started"] == false {
        incidents.insert(id.into(), previous);
    }
    Ok(result)
}
