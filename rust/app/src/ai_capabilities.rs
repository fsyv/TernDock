use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{
    ai_privacy::AiPrivacy,
    app_lock::AppLock,
    external_mcp::{Session, renderer::read_terminal},
    remote_desktop::RemoteDesktops,
    ssh::sftp,
    terminal_popup::handoff::renderer_request,
};

const MAX_SCOPES_PER_WINDOW: usize = 128;
const MAX_SESSIONS_PER_SCOPE: usize = 400;
const MAX_SCOPE_BYTES: usize = 2 * 1024 * 1024;

type WindowScopes = HashMap<String, Arc<Vec<Session>>>;

#[derive(Default)]
pub(crate) struct ChatScopes(Mutex<HashMap<String, WindowScopes>>);

impl ChatScopes {
    fn get(&self, owner: &str, chat: &str) -> Option<Arc<Vec<Session>>> {
        self.0.lock().unwrap().get(owner)?.get(chat).cloned()
    }

    pub(crate) fn clear_window(&self, owner: &str) {
        self.0.lock().unwrap().remove(owner);
    }

    pub(crate) fn clear_chat(&self, owner: &str, chat: &str) {
        if let Some(scopes) = self.0.lock().unwrap().get_mut(owner) {
            scopes.remove(chat);
        }
    }
}

fn authorize(window: &WebviewWindow, chat: &str) -> Result<(), String> {
    if !(window.label() == "main" || window.label().starts_with("session-window-"))
        || chat.trim().is_empty()
        || chat.len() > 512
        || chat.chars().any(char::is_control)
        || chat == "__external_mcp__"
    {
        return Err("Unauthorized AI capability scope".into());
    }
    window.state::<AppLock>().require_unlocked()
}

#[tauri::command]
pub(crate) fn update_ai_scope(
    window: WebviewWindow,
    chat_session_id: String,
    sessions: Value,
    merge: bool,
    delegation_tag: Option<String>,
) -> Result<Value, String> {
    authorize(&window, &chat_session_id)?;
    if delegation_tag.is_some() {
        return Err("Plugin delegated AI scope is unavailable".into());
    }
    if sessions.to_string().len() > MAX_SCOPE_BYTES {
        return Err("AI terminal scope is too large".into());
    }
    let mut sessions: Vec<Session> =
        serde_json::from_value(sessions).map_err(|_| "Invalid AI terminal scope")?;
    if sessions.len() > MAX_SESSIONS_PER_SCOPE {
        return Err("AI terminal scope has too many sessions".into());
    }
    sessions.retain(Session::valid);
    let state = window.state::<ChatScopes>();
    let mut windows = state.0.lock().unwrap();
    let scopes = windows.entry(window.label().into()).or_default();
    if scopes.len() >= MAX_SCOPES_PER_WINDOW && !scopes.contains_key(&chat_session_id) {
        return Err("Too many AI scopes in this window".into());
    }
    if merge && let Some(previous) = scopes.get(&chat_session_id) {
        let mut combined = previous.as_ref().clone();
        for session in sessions {
            if let Some(old) = combined.iter_mut().find(|old| old.id() == session.id()) {
                *old = session;
            } else if combined.len() < MAX_SESSIONS_PER_SCOPE {
                combined.push(session);
            } else {
                return Err("AI terminal scope has too many sessions".into());
            }
        }
        sessions = combined;
    }
    scopes.insert(chat_session_id, Arc::new(sessions));
    Ok(json!({"ok":true}))
}

#[tauri::command]
pub(crate) async fn ai_capability(
    window: WebviewWindow,
    rpc_method: String,
    params: Value,
    chat_session_id: String,
    delegation_tag: Option<String>,
) -> Value {
    inspect(
        &window,
        &rpc_method,
        &params,
        &chat_session_id,
        delegation_tag,
    )
    .await
    .unwrap_or_else(|error| json!({"ok":false,"error":error}))
}

async fn inspect(
    window: &WebviewWindow,
    method: &str,
    params: &Value,
    chat: &str,
    delegation: Option<String>,
) -> Result<Value, String> {
    authorize(window, chat)?;
    if delegation.is_some() {
        return Err("Plugin delegated AI scope is unavailable".into());
    }
    let scope = window.state::<ChatScopes>();
    let selection = scope
        .get(window.label(), chat)
        .ok_or("AI terminal scope is unavailable")?;
    let privacy = window.state::<AiPrivacy>();
    let valid_privacy = privacy.request("checkSession".into(), json!(chat)).await;
    if valid_privacy["ok"] != true {
        return Err("AI privacy policy is unavailable for this conversation".into());
    }
    let app = window.app_handle();
    let value = match method {
        "netcatty/getContext" => json!({
            "environment":"netcatty-terminal", "description":"Terminal sessions scoped to this chat.",
            "hosts":*selection,"hostCount":selection.len(),
        }),
        "netcatty/readContext" | "netcatty/readRemoteScreen" => {
            let explicit = params["sessionId"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let session = match explicit {
                Some(id) => selection.iter().find(|session| session.id() == id),
                None if selection.len() == 1 => selection.first(),
                None => None,
            }
            .ok_or("A terminal session in this scope is required")?;
            let graphical = matches!(session.protocol(), "rdp" | "vnc");
            if method == "netcatty/readContext" && !graphical {
                read_terminal(
                    app,
                    window.label(),
                    session.id(),
                    params,
                    params["includeReadinessContext"] == true,
                )
                .await?
            } else if method == "netcatty/readRemoteScreen" && graphical {
                let desktops = app.state::<RemoteDesktops>();
                let owner = desktops
                    .capability_owner(window.label(), session.id())
                    .ok_or("The scoped remote desktop is disconnected")?;
                renderer_request(app, &owner, "remoteDesktop.readScreen", json!({
                    "sessionId":session.id(), "quality":params["quality"].as_str(),
                    "cropX":params["cropX"].as_f64(), "cropY":params["cropY"].as_f64(),
                    "cropWidth":params["cropWidth"].as_f64(), "cropHeight":params["cropHeight"].as_f64(),
                })).await?
            } else {
                return Err("The selected session does not support this read operation".into());
            }
        }
        "netcatty/sftp/list" | "netcatty/sftp/read" | "netcatty/sftp/stat"
        | "netcatty/sftp/home" => {
            let id = params["sessionId"]
                .as_str()
                .ok_or("sessionId is required")?;
            let session = selection
                .iter()
                .find(|session| session.id() == id)
                .ok_or("SFTP session is outside the current AI scope")?;
            if !session.can_read_sftp() {
                return Err("This session has no active SFTP connection".into());
            }
            let operation = sftp::ScopedRead::from_tool(
                method.strip_prefix("netcatty/sftp/").unwrap_or_default(),
                params["path"].as_str(),
            )?;
            sftp::scoped_read(app, window.label(), id, operation).await?
        }
        _ => return Err("AI capability is unavailable".into()),
    };
    authorize(window, chat)?;
    let valid_privacy = privacy.request("checkSession".into(), json!(chat)).await;
    if valid_privacy["ok"] != true
        || !scope
            .get(window.label(), chat)
            .is_some_and(|current| Arc::ptr_eq(&current, &selection))
    {
        return Err("The AI terminal scope or privacy policy changed during the request".into());
    }
    Ok(value)
}
