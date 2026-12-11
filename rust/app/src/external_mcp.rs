mod approval;
mod catalog;
pub(crate) use catalog::{catty_vault_review_tools, use_vault};
mod client_setup;
mod files;
pub(crate) use files::{plan_sftp_mutation, plan_sftp_transfer};
mod launcher;
pub(crate) mod renderer;
pub(crate) mod screen;
pub(crate) mod agent;
mod server;
pub(crate) mod session_recovery;
pub(crate) use launcher::bootstrap;

use std::{
    fs,
    io::Write,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::{sync::Mutex as AsyncMutex, time::sleep};

use crate::app_lock::AppLock;

const CHAT_ID: &str = "__external_mcp__";
const HTTP_PORT: u16 = 47391;
const LOOPBACK: IpAddr = IpAddr::V4(Ipv4Addr::LOCALHOST);
const MAX_SCOPE_SESSIONS: usize = 400;

fn timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(crate) struct Scope {
    token: Mutex<String>,
    active: AtomicBool,
    sessions: Mutex<Vec<Session>>,
    privacy_session: String,
    redaction: Mutex<Value>,
    privacy_revision: AtomicU64,
    permission_mode: Mutex<PermissionMode>,
    approvals: approval::Approvals,
    recovery: session_recovery::Recovery,
    last_activity: AtomicU64,
}

impl Scope {
    #[cfg(windows)]
    pub(crate) fn command_target(&self, app: &AppHandle, revision: u64, id: &str) -> Result<Session, String> {
        if !self.active.load(Ordering::Acquire) || self.privacy_revision() != revision {
            return Err("External MCP scope changed during the request".into());
        }
        app.state::<AppLock>().require_unlocked()?;
        if self.permission_mode() == PermissionMode::Observer {
            return Err("Terminal execution is unavailable in Observer mode".into());
        }
        self.sessions.lock().unwrap().iter().find(|session| session.id() == id).cloned()
            .ok_or_else(|| "Terminal session is outside the external MCP scope".into())
    }

    #[cfg(windows)]
    pub(crate) async fn confirm_command(&self, app: &AppHandle, args: &Value, target: Value) -> Result<(), String> {
        self.approvals.confirm(app, "terminal_execute", args, target).await
    }

    fn record_activity(&self) {
        self.last_activity.store(timestamp(), Ordering::Relaxed);
    }

    fn set_redaction(&self, config: &Value) {
        let mut current = self.redaction.lock().unwrap();
        if *current != *config {
            *current = config.clone();
            self.privacy_revision.fetch_add(1, Ordering::Release);
        }
    }

    fn privacy_revision(&self) -> u64 {
        self.privacy_revision.load(Ordering::Acquire)
    }

    fn permission_mode(&self) -> PermissionMode {
        *self.permission_mode.lock().unwrap()
    }

    fn set_permission_mode(&self, mode: PermissionMode) {
        let mut current = self.permission_mode.lock().unwrap();
        if *current != mode {
            *current = mode;
            self.privacy_revision.fetch_add(1, Ordering::Release);
        }
    }

    async fn environment(&self, app: &AppHandle) -> Result<Value, String> {
        let value = {
            let hosts = self.sessions.lock().unwrap();
            json!({"environment":"netcatty-terminal",
                "description":"Scoped terminal sessions available to the agent.",
                "hosts":*hosts,"hostCount":hosts.len(),
                "activePortForwardTunnels":app.state::<crate::ssh::port_forward::PortForwards>().external_tunnels()})
        };
        self.redact(app, value).await
    }

    async fn redact(&self, app: &AppHandle, value: Value) -> Result<Value, String> {
        self.apply_privacy(app, "redactExternal", value).await
    }

    async fn restore(&self, app: &AppHandle, value: Value) -> Result<Value, String> {
        self.apply_privacy(app, "restoreExternal", value).await
    }

    async fn apply_privacy(
        &self,
        app: &AppHandle,
        operation: &str,
        value: Value,
    ) -> Result<Value, String> {
        let config = self.redaction.lock().unwrap().clone();
        if config.is_null() {
            return Err("External MCP privacy settings are unavailable".into());
        }
        if config["enabled"] != true {
            return Ok(value);
        }
        let result = app
            .state::<crate::ai_privacy::AiPrivacy>()
            .request(
                operation.into(),
                json!({"session":self.privacy_session,"revision":self.privacy_revision(),
                    "config":config,"value":value}),
            )
            .await;
        if result["ok"] != true || *self.redaction.lock().unwrap() != config {
            return Err("External MCP privacy could not safely process this value".into());
        }
        Ok(result["value"].clone())
    }
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Session {
    session_id: String,
    #[serde(default)]
    host_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    saved_host_id: String,
    #[serde(default)]
    hostname: String,
    #[serde(default)]
    label: String,
    #[serde(default)]
    username: String,
    #[serde(default)]
    protocol: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    shell_type: String,
    #[serde(default)]
    device_type: String,
    connected: bool,
    #[serde(default)]
    host_chain: Vec<HostHop>,
    #[serde(default)]
    active_port_forwards: Vec<PortForward>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct HostHop {
    host_id: String,
    label: Option<String>,
    hostname: Option<String>,
}

#[derive(Clone, Deserialize, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct PortForward {
    rule_id: String,
    label: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    local_port: Option<u16>,
    status: Option<String>,
}

impl Session {
    pub(crate) fn id(&self) -> &str {
        &self.session_id
    }

    pub(crate) fn protocol(&self) -> &str {
        &self.protocol
    }

    pub(crate) fn can_read_sftp(&self) -> bool {
        self.connected && matches!(self.protocol.as_str(), "ssh" | "sftp" | "mosh" | "et")
    }

    pub(crate) fn host_key(&self) -> &str {
        if self.host_id.is_empty() { &self.session_id } else { &self.host_id }
    }

    pub(crate) fn supports_reviewed_command(&self) -> bool {
        self.connected && matches!(self.protocol.as_str(), "local" | "ssh" | "mosh" | "et")
            && self.device_type != "network"
    }

    pub(crate) fn same_command_target(&self, other: &Self) -> bool {
        self.supports_reviewed_command() && self.same_endpoint(other)
    }

    pub(crate) fn same_endpoint(&self, other: &Self) -> bool {
        self.session_id == other.session_id
            && self.host_id == other.host_id
            && self.saved_host_id == other.saved_host_id
            && self.protocol == other.protocol
            && self.hostname == other.hostname
            && self.username == other.username
    }

    pub(crate) fn shell_hint(&self) -> &str {
        &self.shell_type
    }

    pub(crate) fn command_label(&self) -> String {
        let label = if self.label.is_empty() { &self.protocol } else { &self.label };
        if self.hostname.is_empty() {
            label.to_owned()
        } else {
            format!("{label} ({})", self.hostname)
        }
    }

    pub(crate) fn valid(&self) -> bool {
        !self.session_id.is_empty()
            && self.session_id.len() <= 256
            && !self.session_id.chars().any(char::is_control)
            && self.protocol.len() <= 32
            && self.os.len() <= 32
    }
}

#[derive(Clone)]
struct Settings {
    persistent: bool,
    idle_minutes: u32,
    session_idle_minutes: u32,
    http: bool,
    http_port: u16,
    custom_bind: bool,
    listen_address: IpAddr,
    client_host: Option<IpAddr>,
    redaction: Value,
    permission_mode: PermissionMode,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum PermissionMode {
    Observer,
    #[default]
    Confirm,
    Auto,
}

impl PermissionMode {
    fn needs_approval_for_reads(self) -> bool {
        self == Self::Confirm
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            persistent: false,
            idle_minutes: 10,
            session_idle_minutes: 10,
            http: false,
            http_port: HTTP_PORT,
            custom_bind: false,
            listen_address: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
            client_host: None,
            redaction: Value::Null,
            permission_mode: PermissionMode::default(),
        }
    }
}

impl Settings {
    fn updated(&self, patch: &Value) -> Result<Self, String> {
        let mut next = self.clone();
        if let Some(mode) = patch["mode"].as_str() {
            next.persistent = mode == "persistent";
        }
        for (key, minutes) in [
            ("idleTimeoutMinutes", &mut next.idle_minutes),
            ("sessionIdleTimeoutMinutes", &mut next.session_idle_minutes),
        ] {
            if let Some(value) = patch[key].as_f64().filter(|value| value.is_finite()) {
                *minutes = value.round().clamp(1.0, 1440.0) as u32;
            }
        }
        if let Some(enabled) = patch["httpEnabled"].as_bool() {
            next.http = enabled;
        }
        if let Some(port) = patch["httpPort"]
            .as_u64()
            .filter(|port| (1024..=65535).contains(port))
        {
            next.http_port = port as u16;
        }
        if let Some(custom) = patch["httpAllowCustomBind"].as_bool() {
            next.custom_bind = custom;
        }
        if let Some(address) = patch["httpListenAddress"].as_str() {
            next.listen_address = address
                .trim()
                .parse()
                .map_err(|_| "Listen address must be an IP address")?;
        }
        if let Some(address) = patch["httpClientHost"].as_str() {
            next.client_host = if address.trim().is_empty() {
                None
            } else {
                let ip: IpAddr = address
                    .trim()
                    .parse()
                    .map_err(|_| "Client address must be a reachable IP")?;
                if ip.is_unspecified() {
                    return Err("Client address must be a reachable IP".into());
                }
                Some(ip)
            };
        }
        if let Some(redaction) = patch.get("redaction") {
            next.redaction = redaction.clone();
        }
        Ok(next)
    }

    fn address(&self) -> SocketAddr {
        SocketAddr::new(
            if self.custom_bind {
                self.listen_address
            } else {
                LOOPBACK
            },
            self.http_port,
        )
    }

    fn url(&self) -> Option<String> {
        let address = self.address();
        let host = if address.ip().is_unspecified() {
            self.client_host?
        } else {
            address.ip()
        };
        Some(format!(
            "http://{}{}",
            SocketAddr::new(host, address.port()),
            server::PATH
        ))
    }
}

struct Running {
    scope: Arc<Scope>,
    internal: server::Listener,
    http: Option<server::Listener>,
    discovery: PathBuf,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.scope.active.store(false, Ordering::Release);
        let _ = fs::remove_file(&self.discovery);
    }
}

impl Running {
    async fn stop(&mut self) {
        self.scope.active.store(false, Ordering::Release);
        if let Some(http) = &mut self.http {
            http.stop().await;
        }
        self.internal.stop().await;
    }
}

#[derive(Default)]
struct State {
    settings: Settings,
    running: Option<Running>,
    http_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct ExternalMcp(AsyncMutex<State>);

pub(crate) async fn permits_ai_writes(app: &AppHandle) -> bool {
    ai_permission_mode(app).await != PermissionMode::Observer
}

pub(crate) async fn ai_permission_mode(app: &AppHandle) -> PermissionMode {
    app.state::<ExternalMcp>().0.lock().await.settings.permission_mode
}

fn discovery_path(app: &AppHandle) -> Result<PathBuf, String> {
    Ok(app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?
        .join("external-mcp")
        .join("discovery.json"))
}

fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or("External MCP state directory is missing")?;
    fs::create_dir_all(parent).map_err(|error| error.to_string())?;
    let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|error| error.to_string())?;
    temp.write_all(bytes).map_err(|error| error.to_string())?;
    temp.persist(path)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

fn discovery(running: &Running, token: &str, mode: PermissionMode) -> Result<(), String> {
    let data = json!({"version":1,"host":"127.0.0.1","port":running.internal.address().port(),
        "token":token,"pid":std::process::id(),"permissionMode":mode,"chatSessionId":CHAT_ID});
    let bytes = serde_json::to_vec(&data).map_err(|error| error.to_string())?;
    write_file(&running.discovery, &bytes)
}

fn mint_token() -> Result<String, String> {
    let mut random = [0u8; 32];
    SystemRandom::new()
        .fill(&mut random)
        .map_err(|_| "Could not create MCP credentials")?;
    Ok(random.iter().map(|byte| format!("{byte:02x}")).collect())
}

impl State {
    fn status(&self, app: &AppHandle) -> Value {
        let running = self.running.as_ref();
        let settings = &self.settings;
        let url = settings.url();
        let discovery = discovery_path(app).ok();
        let launcher = std::env::current_exe().ok();
        let launcher_env = discovery.as_deref().map(launcher::environment);
        let last = running.map(|runtime| runtime.scope.last_activity.load(Ordering::Relaxed));
        let count = running.map_or(0, |runtime| runtime.scope.sessions.lock().unwrap().len());
        let listening = running.is_some_and(|runtime| runtime.http.is_some());
        let missing_host = settings.address().ip().is_unspecified() && url.is_none();
        json!({
            "ok":true,"enabled":running.is_some(),"state":if running.is_some(){"running"}else{"disabled"},
            "host":"127.0.0.1","port":running.map(|runtime| runtime.internal.address().port()),
            "discoveryPath":discovery,"launcherPath":launcher,"launcherEnv":launcher_env,"chatSessionId":CHAT_ID,
            "exposedSessionCount":count,"mode":if settings.persistent{"persistent"}else{"temporary"},
            "idleTimeoutMinutes":settings.idle_minutes,"sessionIdleTimeoutMinutes":settings.session_idle_minutes,
            "lastActivityAt":last,"idleExpiresAt":last.filter(|_| !settings.persistent)
                .map(|last|last+u64::from(settings.idle_minutes)*60_000),
            "permissionMode":settings.permission_mode,"hostRunning":running.is_some(),"error":null,"redaction":settings.redaction,
            "http":{"enabled":settings.http,"listening":listening,"port":settings.http_port,
                "listenAddress":settings.address().ip().to_string(),"allowCustomBind":settings.custom_bind,
                "clientHost":settings.client_host.map(|host|host.to_string()).unwrap_or_default(),"url":url,
                "bearerToken":running.filter(|_| listening).map(|runtime| runtime.scope.token.lock().unwrap().clone()),
                "state":if self.http_error.is_some(){"error"}else if listening{"running"}else{"disabled"},
                "error":self.http_error,"errorCode":if missing_host{Some("client_host_required")}else{None}}
        })
    }

    async fn apply_http(&mut self, app: &AppHandle) {
        self.http_error = None;
        let Some(runtime) = self.running.as_mut() else {
            return;
        };
        let desired = self.settings.address();
        if self.settings.http
            && runtime
                .http
                .as_ref()
                .is_some_and(|http| http.address() == desired)
        {
            return;
        }
        if let Some(mut previous) = runtime.http.take() {
            previous.stop().await;
        }
        if self.settings.http {
            match server::Listener::start(app.clone(), desired, runtime.scope.clone()).await {
                Ok(listener) => runtime.http = Some(listener),
                Err(error) => self.http_error = Some(error),
            }
        }
    }

    async fn enable(&mut self, app: &AppHandle) -> Result<bool, String> {
        if self.settings.redaction.is_null() {
            return Err("External MCP privacy settings are unavailable".into());
        }
        if self.running.is_some() {
            return Ok(false);
        }
        let file = discovery_path(app)?;
        let scope = Arc::new(Scope {
            token: Mutex::new(mint_token()?),
            active: AtomicBool::new(true),
            sessions: Mutex::default(),
            privacy_session: uuid::Uuid::new_v4().to_string(),
            redaction: Mutex::new(self.settings.redaction.clone()),
            privacy_revision: AtomicU64::new(0),
            permission_mode: Mutex::new(self.settings.permission_mode),
            approvals: approval::Approvals::default(),
            recovery: session_recovery::Recovery::default(),
            last_activity: AtomicU64::new(timestamp()),
        });
        let internal =
            server::Listener::start(app.clone(), SocketAddr::new(LOOPBACK, 0), scope.clone())
                .await?;
        let running = Running {
            scope,
            internal,
            http: None,
            discovery: file,
        };
        discovery(
            &running,
            &running.scope.token.lock().unwrap(),
            self.settings.permission_mode,
        )?;
        self.running = Some(running);
        self.apply_http(app).await;
        Ok(true)
    }
}

impl ExternalMcp {
    pub(crate) fn stop(&self) {
        if let Ok(mut state) = self.0.try_lock() {
            state.running.take();
        }
    }
}

async fn watch_idle(app: AppHandle, scope: Arc<Scope>) {
    loop {
        sleep(Duration::from_secs(1)).await;
        let mut state = app.state::<ExternalMcp>().inner().0.lock().await;
        if !state
            .running
            .as_ref()
            .is_some_and(|running| Arc::ptr_eq(&running.scope, &scope))
        {
            break;
        }
        if !state.settings.persistent
            && timestamp().saturating_sub(scope.last_activity.load(Ordering::Relaxed))
                >= u64::from(state.settings.idle_minutes) * 60_000
        {
            if let Some(mut running) = state.running.take() {
                running.stop().await;
            }
            break;
        }
    }
}

#[tauri::command]
pub async fn external_mcp(window: WebviewWindow, operation: String, mut input: Value) -> Value {
    if !matches!(window.label(), "main" | "settings")
        || window.state::<AppLock>().require_unlocked().is_err()
    {
        return json!({"ok":false,"error":"Unauthorized IPC sender"});
    }
    let app = window.app_handle();
    if operation == "approvalAlertMode" {
        return app.state::<approval::ApprovalAttention>().set_mode(app, input["mode"].as_str());
    }
    if operation == "clientSetup" {
        return client_setup::request(app, &input)
            .await
            .unwrap_or_else(|error| json!({"ok":false,"state":"error","error":error}));
    }
    if operation == "configure"
        && let Some(redaction) = input.get("redaction")
        && !redaction.is_null()
    {
        let normalized = app
            .state::<crate::ai_privacy::AiPrivacy>()
            .request("normalizeExternal".into(), redaction.clone())
            .await;
        if normalized["ok"] != true {
            return normalized;
        }
        input["redaction"] = normalized["value"].clone();
    }
    let managed = window.state::<ExternalMcp>();
    let mut state = managed.0.lock().await;
    if window.state::<AppLock>().require_unlocked().is_err() {
        return json!({"ok":false,"error":"Unauthorized IPC sender"});
    }
    let outcome = match operation.as_str() {
        "status" => Ok(()),
        "permissionMode" => match serde_json::from_value::<PermissionMode>(input["mode"].clone()) {
            Ok(mode) => {
                if state.settings.permission_mode != mode
                    && let Some(runtime) = &state.running
                {
                    if let Err(error) =
                        discovery(runtime, &runtime.scope.token.lock().unwrap(), mode)
                    {
                        return json!({"ok":false,"error":error});
                    }
                    runtime.scope.set_permission_mode(mode);
                }
                state.settings.permission_mode = mode;
                Ok(())
            }
            Err(_) => Err("Invalid external MCP permission mode".into()),
        },
        "approval" | "approvalReview" => {
            let id = input["approvalId"].as_str().unwrap_or_default();
            let approved = input["approved"] == true;
            let review = operation == "approvalReview";
            let accepted = window.state::<CattyApprovals>().answer(id, review, approved) || state.running.as_ref().is_some_and(|runtime| {
                if review {
                    runtime.scope.approvals.pending(id)
                } else {
                    runtime
                        .scope
                        .approvals
                        .respond(id, approved)
                }
            });
            return json!({"ok":accepted,"accepted":accepted});
        }
        "enabled" if input["enabled"] == true => match state.enable(app).await {
            Ok(started) => {
                if started && let Some(running) = &state.running {
                    tokio::spawn(watch_idle(app.clone(), running.scope.clone()));
                }
                Ok(())
            }
            Err(error) => Err(error),
        },
        "enabled" => {
            if let Some(mut running) = state.running.take() {
                running.stop().await;
            }
            state.http_error = None;
            Ok(())
        }
        "configure" => match state.settings.updated(&input) {
            Ok(next) => {
                let rotation = match &state.running {
                    Some(runtime) if input["rotateHttpToken"] == true => match mint_token()
                        .and_then(|token| {
                            discovery(runtime, &token, next.permission_mode).map(|()| token)
                        }) {
                        Ok(token) => Some((runtime, token)),
                        Err(error) => return json!({"ok":false,"error":error}),
                    },
                    _ => None,
                };
                if input.get("redaction").is_some() {
                    let applied = app
                        .state::<crate::ai_privacy::AiPrivacy>()
                        .request("configure".into(), next.redaction.clone())
                        .await;
                    if applied["ok"] != true && !next.redaction.is_null() {
                        if let Some((runtime, _)) = rotation {
                            let _ = discovery(
                                runtime,
                                &runtime.scope.token.lock().unwrap(),
                                state.settings.permission_mode,
                            );
                        }
                        return applied;
                    }
                    if let Some(runtime) = &state.running {
                        runtime.scope.set_redaction(&next.redaction);
                    }
                }
                if let Some((runtime, token)) = rotation {
                    *runtime.scope.token.lock().unwrap() = token;
                    runtime.scope.privacy_revision.fetch_add(1, Ordering::Release);
                    runtime
                        .scope
                        .privacy_revision
                        .fetch_add(1, Ordering::Release);
                }
                if (next.persistent != state.settings.persistent
                    || next.idle_minutes != state.settings.idle_minutes)
                    && let Some(runtime) = &state.running
                {
                    runtime.scope.record_activity();
                }
                state.settings = next;
                state.apply_http(app).await;
                if input.get("redaction").is_some_and(Value::is_null) {
                    Err("Invalid AI privacy configuration".into())
                } else {
                    Ok(())
                }
            }
            Err(error) => Err(error),
        },
        "sessions" | "mergeSessions"
            if window.label() == "main" && input["chatSessionId"] == CHAT_ID =>
        {
            if input["sessions"].to_string().len() > 2 * 1024 * 1024 {
                return json!({"ok":false,"error":"External MCP session list is too large"});
            }
            match serde_json::from_value::<Vec<Session>>(input["sessions"].take()) {
                Ok(mut sessions) if sessions.len() <= MAX_SCOPE_SESSIONS => {
                    sessions.retain(Session::valid);
                    if let Some(runtime) = &state.running {
                        let mut current = runtime.scope.sessions.lock().unwrap();
                        if operation == "mergeSessions" {
                            let mut combined = current.clone();
                            for session in sessions {
                                if let Some(existing) = combined
                                    .iter_mut()
                                    .find(|existing| existing.session_id == session.session_id)
                                {
                                    *existing = session;
                                } else if combined.len() < MAX_SCOPE_SESSIONS {
                                    combined.push(session);
                                } else {
                                    return json!({"ok":false,"error":"External MCP session list is too large"});
                                }
                            }
                            *current = combined;
                        } else {
                            *current = sessions;
                        }
                    }
                    return json!({"ok":true});
                }
                _ => Err("Invalid external MCP session list".into()),
            }
        }
        _ => Err("External MCP operation unavailable".into()),
    };
    if let Err(error) = outcome {
        return json!({"ok":false,"error":error});
    }
    state.status(app)
}

pub(crate) use approval::{ApprovalAttention, CattyApprovals};
