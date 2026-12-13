use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{
    ai_privacy::AiPrivacy,
    app_lock::AppLock,
    external_mcp::{Session, renderer::read_terminal, screen, session_recovery::Recovery, use_vault},
    ssh::sftp,
};

mod attachments;
pub(crate) mod commands;
mod session_actions;
pub(crate) mod sftp_actions;

const MAX_SCOPES_PER_WINDOW: usize = 128;
const MAX_SESSIONS_PER_SCOPE: usize = 400;
const MAX_SCOPE_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Default)]
struct ChatScope {
    terminals: Arc<Vec<Session>>,
    attachments: Arc<Vec<Arc<attachments::Attachment>>>,
    lifetime: Arc<()>,
    recovery: Arc<Recovery>,
}

#[cfg(windows)]
pub(crate) struct ScopedReads {
    window: WebviewWindow,
    chat: String,
    lifetime: Arc<()>,
}

#[cfg(windows)]
impl ScopedReads {
    pub(crate) fn bind(window: &WebviewWindow, chat: &str) -> Result<Self, String> {
        authorize(window, chat)?;
        let scope = window
            .state::<ChatScopes>()
            .get(window.label(), chat)
            .ok_or("AI terminal scope is unavailable")?;
        let reads = Self {
            window: window.clone(),
            chat: chat.into(),
            lifetime: scope.lifetime,
        };
        reads.verify()?;
        Ok(reads)
    }

    pub(crate) fn verify(&self) -> Result<(), String> {
        self.scope().map(|_| ())
    }

    fn scope(&self) -> Result<ChatScope, String> {
        authorize(&self.window, &self.chat)?;
        let owner = self.window.label();
        if self.window.state::<commands::Commands>().chat_cancelled(owner, &self.chat) {
            return Err("The conversation's tool scope is no longer active".into());
        }
        self.window
            .state::<ChatScopes>()
            .get(owner, &self.chat)
            .filter(|current| Arc::ptr_eq(&current.lifetime, &self.lifetime))
            .ok_or_else(|| "The conversation's tool scope is no longer active".into())
    }

    pub(crate) async fn call(&self, method: &str, args: Value) -> Result<Value, String> {
        let before = self.scope()?;
        let privacy = self.window.state::<AiPrivacy>();
        let policy = privacy.request("checkSession".into(), json!(self.chat)).await;
        if policy["ok"] != true {
            return Err("AI privacy policy is unavailable for this conversation".into());
        }
        let params = self.transform("restoreStrict", args).await?;
        self.verify()?;
        let result = inspect(&self.window, method, &params, &self.chat, None).await;
        let result = match result {
            Ok(mut value) => {
                if method == "netcatty/readAttachment" {
                    if !value["text"].is_string() {
                        return Err("The attachment has no readable text".into());
                    }
                    if let Some(fields) = value.as_object_mut() {
                        fields.remove("base64Data");
                    }
                }
                Ok(self.transform("redact", value).await?)
            }
            Err(error) => {
                let error = self.transform("redact", json!(error)).await?;
                Err(error.as_str().unwrap_or("Scoped tool failed").to_owned())
            }
        };
        if privacy.request("checkSession".into(), json!(self.chat)).await != policy {
            return Err("AI privacy policy changed during the tool call".into());
        }
        let after = self.scope()?;
        let unchanged = match method {
            "netcatty/listAttachments" | "netcatty/readAttachment" => {
                Arc::ptr_eq(&before.attachments, &after.attachments)
            }
            "netcatty/readContext" | "netcatty/getContext" => {
                Arc::ptr_eq(&before.terminals, &after.terminals)
            }
            method if method.starts_with("netcatty/sftp/") => {
                Arc::ptr_eq(&before.terminals, &after.terminals)
            }
            _ => true,
        };
        if !unchanged {
            return Err("The conversation's tool scope changed during the call".into());
        }
        result
    }

    async fn transform(&self, operation: &str, value: Value) -> Result<Value, String> {
        let mut result = self.window.state::<AiPrivacy>().request(
            "transform".into(),
            json!({"chatSessionId":self.chat,"operation":operation,"value":value}),
        ).await;
        if result["ok"] != true {
            return Err("AI privacy could not safely process the tool call".into());
        }
        result.as_object_mut()
            .and_then(|result| result.remove("value"))
            .ok_or_else(|| "AI privacy returned an invalid tool response".into())
    }
}

type WindowScopes = HashMap<String, ChatScope>;

#[derive(Default)]
pub(crate) struct ChatScopes(Mutex<HashMap<String, WindowScopes>>);

impl ChatScopes {
    fn get(&self, owner: &str, chat: &str) -> Option<ChatScope> {
        self.0.lock().unwrap().get(owner)?.get(chat).cloned()
    }

    fn remove_terminal(&self, owner: &str, chat: &str, id: &str, lifetime: &Arc<()>) {
        let mut state = self.0.lock().unwrap();
        if let Some(scope) = state.get_mut(owner).and_then(|chats| chats.get_mut(chat))
            && Arc::ptr_eq(&scope.lifetime, lifetime) {
            Arc::make_mut(&mut scope.terminals).retain(|entry| entry.id() != id);
        }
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

#[tauri::command]
pub(crate) fn update_ai_live_sessions(
    window: WebviewWindow,
    sessions: Value,
) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("Only the main window can update live terminal metadata".into());
    }
    window.state::<AppLock>().require_unlocked()?;
    let sessions = parse_sessions(sessions)?;
    let live: HashMap<_, _> = sessions
        .iter()
        .map(|session| (session.id(), session))
        .collect();
    let state = window.state::<ChatScopes>();
    let mut windows = state.0.lock().unwrap();
    for scope in windows.values_mut().flat_map(HashMap::values_mut) {
        let updated: Vec<_> = scope
            .terminals
            .iter()
            .map(|source| live.get(source.id()).copied().unwrap_or(source).clone())
            .collect();
        if updated != *scope.terminals {
            scope.terminals = Arc::new(updated);
        }
    }
    Ok(json!({"ok":true,"count":live.len()}))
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
    let mut sessions = parse_sessions(sessions)?;
    let state = window.state::<ChatScopes>();
    let mut windows = state.0.lock().unwrap();
    let chat = chat_entry(&mut windows, window.label(), chat_session_id)?;
    if merge {
        let mut combined = chat.terminals.as_ref().clone();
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
    let count = sessions.len();
    if *chat.terminals != sessions {
        chat.terminals = Arc::new(sessions);
    }
    Ok(json!({"ok":true,"count":count}))
}

fn chat_entry<'a>(
    windows: &'a mut HashMap<String, WindowScopes>,
    owner: &str,
    chat: String,
) -> Result<&'a mut ChatScope, String> {
    let scopes = windows.entry(owner.into()).or_default();
    if scopes.len() >= MAX_SCOPES_PER_WINDOW && !scopes.contains_key(&chat) {
        return Err("Too many AI scopes in this window".into());
    }
    Ok(scopes.entry(chat).or_default())
}

#[tauri::command]
pub(crate) fn update_ai_attachments(
    window: WebviewWindow,
    chat_session_id: String,
    attachments: Value,
) -> Result<Value, String> {
    authorize(&window, &chat_session_id)?;
    let inputs = serde_json::from_value(attachments).map_err(|_| "Invalid chat attachments")?;
    let state = window.state::<ChatScopes>();
    let mut windows = state.0.lock().unwrap();
    let chat = chat_entry(&mut windows, window.label(), chat_session_id)?;
    let mut next = chat.attachments.as_ref().clone();
    attachments::merge(&mut next, inputs)?;
    chat.attachments = Arc::new(next);
    Ok(json!({"ok":true}))
}

fn parse_sessions(sessions: Value) -> Result<Vec<Session>, String> {
    if sessions.to_string().len() > MAX_SCOPE_BYTES {
        return Err("AI terminal scope is too large".into());
    }
    let mut sessions: Vec<Session> =
        serde_json::from_value(sessions).map_err(|_| "Invalid AI terminal scope")?;
    if sessions.len() > MAX_SESSIONS_PER_SCOPE {
        return Err("AI terminal scope has too many sessions".into());
    }
    sessions.retain(Session::valid);
    Ok(sessions)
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
    let selected_chat = scope
        .get(window.label(), chat)
        .ok_or("AI terminal scope is unavailable")?;
    let selection = &selected_chat.terminals;
    let reads_attachment = matches!(
        method,
        "netcatty/listAttachments" | "netcatty/readAttachment"
    );
    let reads_terminal = matches!(
        method,
        "netcatty/getContext" | "netcatty/readContext" | "netcatty/readRemoteScreen"
    ) || method.starts_with("netcatty/sftp/");
    let privacy = window.state::<AiPrivacy>();
    let valid_privacy = privacy.request("checkSession".into(), json!(chat)).await;
    if valid_privacy["ok"] != true {
        return Err("AI privacy policy is unavailable for this conversation".into());
    }
    let app = window.app_handle();
    if let Some(tool) = sftp_actions::tool(method) {
        return sftp_actions::run(window, chat, tool, params, &valid_privacy).await;
    }
    if matches!(method, "session/close" | "session/reconnect" | "session/recover") {
        return session_actions::run(window, chat, method, params, &valid_privacy).await;
    }
    if method == "vault/hosts/open" {
        return session_actions::open_saved(window, chat, params, &valid_privacy).await;
    }
    let value = match method {
        "netcatty/getContext" => json!({
            "environment":"netcatty-terminal", "description":"Terminal sessions scoped to this chat.",
            "hosts":selection.as_ref(),"hostCount":selection.len(),
        }),
        "netcatty/listAttachments" => attachments::list(&selected_chat.attachments),
        "netcatty/readAttachment" => attachments::read(&selected_chat.attachments, params).await?,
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
            let graphical = matches!(session.protocol(), "rdp" | "vnc" | "sunshine");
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
                screen::capture(app, window.label(), session, params).await?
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
        _ => {
            let scope_current = || {
                authorize(window, chat)?;
                if window.state::<commands::Commands>().chat_cancelled(window.label(), chat)
                    || !scope.get(window.label(), chat).is_some_and(|current| {
                        Arc::ptr_eq(&current.lifetime, &selected_chat.lifetime)
                    })
                {
                    return Err("The conversation changed or was stopped during Vault review".into());
                }
                Ok(())
            };
            let privacy_app = app.clone();
            let privacy_chat = json!(chat);
            let privacy_current = async move {
                let state = privacy_app.state::<AiPrivacy>()
                    .request("checkSession".into(), privacy_chat).await;
                if state != valid_privacy {
                    return Err("The AI privacy policy changed during Vault review".into());
                }
                Ok(())
            };
            use_vault(app, chat, method, params, scope_current, privacy_current).await?
        }
    };
    authorize(window, chat)?;
    let valid_privacy = privacy.request("checkSession".into(), json!(chat)).await;
    if valid_privacy["ok"] != true
        || !scope.get(window.label(), chat).is_some_and(|current| {
            if reads_attachment {
                Arc::ptr_eq(&current.attachments, &selected_chat.attachments)
            } else if reads_terminal {
                Arc::ptr_eq(&current.terminals, selection)
            } else {
                Arc::ptr_eq(&current.lifetime, &selected_chat.lifetime)
            }
        })
    {
        return Err("The AI terminal scope or privacy policy changed during the request".into());
    }
    Ok(value)
}
