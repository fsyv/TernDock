use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use ring::digest::{SHA256, digest};
use russh::keys::{Certificate, HashAlg, PublicKey, PublicKeyOrCertificate};
use russh::{Channel, ChannelMsg, client};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::ipc::Channel as RendererChannel;
use tauri::{Manager, State, WebviewWindow};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;
use uuid::Uuid;

use crate::terminal::flow::OutputFlow;
use crate::terminal::{self, TerminalEvent};

pub(crate) mod agent;
mod algorithms;
pub(crate) mod auth;
pub(crate) mod browser;
pub(crate) mod desktop;
#[cfg(windows)]
pub(crate) mod editor_bridge;
pub(crate) mod diagnostics;
pub(crate) mod directory_completion;
pub(crate) mod et;
mod exec;
pub(crate) mod keygen;
pub(crate) mod metrics;
pub(crate) mod monitor;
pub(crate) mod mosh;
pub(crate) mod one_off;
pub(crate) mod port_forward;
pub(crate) mod proxy;
mod route;
pub mod sftp;
pub(crate) mod session_pwd;
pub(crate) mod remote_history;
pub(crate) mod system;
mod x11;
pub(crate) mod zmodem;

use route::authenticate;
type SshConnection = client::Handle<HostVerifier>;
type ConnectionTests = HashMap<(String, String), watch::Sender<bool>>;

#[derive(Default)]
pub struct SshSessions {
    sessions: Mutex<HashMap<String, Arc<RemoteSession>>>,
    connection_tests: Mutex<ConnectionTests>,
    prompts: Mutex<HashMap<String, PendingHostKey>>,
    auth_prompts: auth::prompts::Requests,
}

struct PendingHostKey {
    owner: String,
    session_id: String,
    output: RendererChannel<TerminalEvent>,
    decision: oneshot::Sender<bool>,
}

impl PendingHostKey {
    fn cancel(self, request_id: &str) {
        let _ = self.output.send(TerminalEvent::HostKeyCancelled {
            request: json!({ "requestId": request_id, "sessionId": self.session_id }),
        });
    }
}
struct RemoteSession {
    owner: String,
    start_command: &'static str,
    epoch: Option<u64>,
    input: mpsc::Sender<RemoteInput>,
    stop: watch::Sender<bool>,
    stopped: watch::Sender<bool>,
    output: Arc<OutputFlow>,
    transport: OnceLock<Arc<Transport>>,
    shell_pid: std::sync::atomic::AtomicU32,
    cwd_probe: tokio::sync::Mutex<()>,
    system_commands: tokio::sync::Mutex<()>,
    tmux: system::tmux::TmuxCache,
    sudo_password: Option<String>,
}

struct Transport {
    connection: SshConnection,
    _jump_connections: Vec<SshConnection>,
    route: ring::digest::Digest,
    algorithms: algorithms::Settings,
    hostname: String,
    username: String,
    port: u16,
    #[cfg(windows)]
    host_id: Option<String>,
    #[cfg(any(windows, target_os = "macos"))]
    agent_sftp_gb18030: std::sync::atomic::AtomicBool,
    file_protocol: sftp::FileProtocol,
    single_channel: bool,
    forwarding: Arc<agent::forwarding::Forwarder>,
    endpoint: port_forward::EndpointKey,
    remote_forwards: Arc<port_forward::RemoteRoutes>,
    abort: tokio_util::sync::CancellationToken,
    disconnected: watch::Receiver<()>,
    metrics: metrics::State,
    remote_software: String,
    ping_allowed: bool,
    x11: Option<Arc<x11::Display>>,
}

impl Transport {
    fn matches(&self, options: &SshOptions) -> bool {
        self.hostname.eq_ignore_ascii_case(options.hostname.trim())
            && self.username == options.username
            && self.port == options.port.filter(|port| *port != 0).unwrap_or(22)
            && self.algorithms == options.algorithms
            && self.route.as_ref()
                == route::fingerprint(options.proxy.as_ref(), &options.jump_hosts).as_ref()
            && self.forwarding.matches(options)
    }
}

enum RemoteInput {
    Write(Vec<u8>),
    Resize(u16, u16),
}

impl SshSessions {
    #[cfg(windows)]
    pub(crate) fn contains(&self, owner: &str, id: &str) -> bool {
        self.get(owner, id).is_some()
    }

    fn get(&self, window: &str, id: &str) -> Option<Arc<RemoteSession>> {
        self.sessions
            .lock()
            .ok()?
            .get(id)
            .filter(|session| session.output.accepts(window))
            .cloned()
    }

    pub fn close_window(&self, owner: &str) {
        if let Ok(sessions) = self.sessions.lock() {
            for session in sessions
                .values()
                .filter(|session| session.output.owned_by(owner))
            {
                session.stop.send_replace(true);
            }
        }
        self.cancel_ssh_prompts(owner);
    }

    pub fn cancel_ssh_prompts(&self, owner: &str) {
        if let Ok(tests) = self.connection_tests.lock() {
            for ((window, _), test) in tests.iter() {
                if window == owner {
                    test.send_replace(true);
                }
            }
        }
        if let Ok(mut prompts) = self.prompts.lock() {
            prompts.retain(|_, prompt| prompt.owner != owner);
        }
        self.auth_prompts.remove_window(owner);
    }

    fn cancel_host_keys(&self, owner: &str, session_id: &str) {
        let pending = {
            let mut prompts = self.prompts.lock().unwrap();
            let ids: Vec<_> = prompts
                .iter()
                .filter(|(_, prompt)| prompt.owner == owner && prompt.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect();
            ids.into_iter()
                .filter_map(|id| prompts.remove(&id).map(|prompt| (id, prompt)))
                .collect::<Vec<_>>()
        };
        for (id, prompt) in pending {
            prompt.cancel(&id);
        }
    }

    pub async fn write(&self, window: &str, id: &str, bytes: Vec<u8>) -> Result<(), String> {
        if let Some(session) = self.get(window, id)
            && !session.output.zmodem.blocks(&bytes)
        {
            session
                .input
                .send(RemoteInput::Write(bytes))
                .await
                .map_err(message)?;
        }
        Ok(())
    }

    pub async fn resize(&self, window: &str, id: &str, cols: u16, rows: u16) -> Result<(), String> {
        if let Some(session) = self.get(window, id) {
            terminal::size(cols, rows)?;
            session
                .input
                .send(RemoteInput::Resize(cols, rows))
                .await
                .map_err(message)?;
        }
        Ok(())
    }

    pub(crate) fn output_flow(&self, window: &str, id: &str) -> Option<Arc<OutputFlow>> {
        self.get(window, id)
            .map(|session| Arc::clone(&session.output))
    }

    pub async fn close(&self, window: &str, id: &str, epoch: Option<u64>) -> Result<(), String> {
        if let Some(session) = self.get(window, id)
            && (epoch.is_none() || session.epoch == epoch)
        {
            let mut stopped = session.stopped.subscribe();
            session.stop.send_replace(true);
            timeout(Duration::from_secs(5), stopped.wait_for(|done| *done))
                .await
                .map_err(message)?
                .map_err(message)?;
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KnownHost {
    id: Option<String>,
    hostname: String,
    port: Option<u16>,
    key_type: Option<String>,
    fingerprint: Option<String>,
    public_key: Option<String>,
}

impl KnownHost {
    fn fingerprint(&self) -> Option<String> {
        let stored = self.fingerprint.as_ref().and_then(|value| {
            let value = value.trim();
            let bare = value
                .get(..7)
                .filter(|prefix| prefix.eq_ignore_ascii_case("sha256:"))
                .map_or(value, |_| &value[7..]);
            (!bare.is_empty()).then(|| format!("SHA256:{}", bare.trim_end_matches('=')))
        });
        let Some(text) = &self.public_key else {
            return stored;
        };
        if let Ok(certificate) = Certificate::from_openssh(text) {
            let legacy = certificate
                .to_bytes()
                .ok()
                .map(|bytes| blob_fingerprint(&bytes));
            if stored.is_none() || stored == legacy {
                let key = PublicKey::new(certificate.public_key().clone(), "");
                return Some(key.fingerprint(HashAlg::Sha256).to_string());
            }
        }
        stored.or_else(|| {
            PublicKey::from_openssh(text)
                .ok()
                .map(|key| key.fingerprint(HashAlg::Sha256).to_string())
        })
    }

    fn corresponds_to(&self, hostname: &str, port: u16) -> bool {
        self.hostname.split(',').any(|pattern| {
            let pattern = pattern.trim();
            let (host, parsed_port) = pattern
                .strip_prefix('[')
                .and_then(|pattern| pattern.rsplit_once("]:"))
                .map_or((pattern, None), |(host, port)| {
                    (host, port.parse::<u16>().ok())
                });
            host.eq_ignore_ascii_case(hostname) && self.port.or(parsed_port).unwrap_or(22) == port
        })
    }
}

fn blob_fingerprint(bytes: &[u8]) -> String {
    format!("SHA256:{}", STANDARD_NO_PAD.encode(digest(&SHA256, bytes)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SshOptions {
    #[serde(default)]
    session_id: String,
    boot_epoch: Option<u64>,
    hostname: String,
    #[serde(default)]
    username: String,
    port: Option<u16>,
    cols: Option<u16>,
    rows: Option<u16>,
    #[serde(default)]
    env: HashMap<String, String>,
    #[serde(default)]
    known_hosts: Vec<KnownHost>,
    verify_host_keys: Option<bool>,
    host_key_unattended: Option<bool>,
    auth_method: Option<String>,
    host_id: Option<String>,
    requires_mfa: Option<bool>,
    totp: Option<auth::totp::Config>,
    password: Option<String>,
    sudo_autofill_password: Option<String>,
    private_key: Option<String>,
    certificate: Option<String>,
    passphrase: Option<String>,
    #[serde(default)]
    identity_file_paths: Vec<String>,
    identity_agent: Option<String>,
    use_ssh_agent: Option<bool>,
    identities_only: Option<bool>,
    #[serde(default)]
    agent_public_keys: Vec<String>,
    agent_forwarding: Option<bool>,
    ssh_tcp_connect_timeout_ms: Option<u64>,
    ssh_auth_ready_timeout_ms: Option<u64>,
    keepalive_interval: Option<u64>,
    keepalive_count_max: Option<usize>,
    proxy: Option<proxy::Proxy>,
    #[serde(default)]
    jump_hosts: Vec<Value>,
    #[serde(flatten)]
    algorithms: algorithms::Settings,
    #[serde(flatten)]
    extra: HashMap<String, Value>,
}

impl SshOptions {
    fn validate(&self) -> Result<(), String> {
        if self.session_id.is_empty()
            || self.username.trim().is_empty()
            || self.hostname.trim().is_empty()
        {
            return Err("SSH requires a session ID, host and username".into());
        }
        if !cfg!(windows) && self.x11_requested() {
            return Err("This SSH option has not been migrated: x11Forwarding".into());
        }
        Ok(())
    }

    fn x11_requested(&self) -> bool {
        self.extra.get("x11Forwarding").and_then(Value::as_bool) == Some(true)
    }
}

struct HostVerifier {
    window: WebviewWindow,
    output: RendererChannel<TerminalEvent>,
    session_id: String,
    epoch: Option<u64>,
    host: String,
    port: u16,
    verify: bool,
    unattended: bool,
    known_hosts: Arc<[KnownHost]>,
    accepted: Arc<Mutex<Option<String>>>,
    banner: Arc<Mutex<String>>,
    forwarding: Arc<agent::forwarding::Forwarder>,
    handshake: watch::Receiver<()>,
    remote_forwards: Arc<port_forward::RemoteRoutes>,
    x11: Option<Arc<x11::Display>>,
    _lifetime: watch::Sender<()>,
}

impl client::Handler for HostVerifier {
    type Error = russh::Error;

    async fn server_channel_open_x11(
        &mut self,
        channel: Channel<client::Msg>,
        _originator_address: &str,
        _originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        if let Some(display) = &self.x11 {
            Arc::clone(display).incoming(channel, reply).await;
        }
        Ok(())
    }

    async fn server_channel_open_forwarded_tcpip(
        &mut self,
        channel: Channel<client::Msg>,
        connected_address: &str,
        connected_port: u32,
        originator_address: &str,
        originator_port: u32,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.remote_forwards.incoming(
            (connected_address, connected_port), (originator_address, originator_port), channel, reply,
        );
        Ok(())
    }

    async fn server_channel_open_agent_forward(
        &mut self,
        channel: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        self.forwarding.incoming(channel, reply).await;
        Ok(())
    }

    async fn auth_banner(
        &mut self,
        banner: &str,
        _session: &mut client::Session,
    ) -> Result<(), Self::Error> {
        let text = banner.chars().take(8192).collect();
        *self.banner.lock().unwrap() = text;
        Ok(())
    }

    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let public_key = key.public_key();
        let fingerprint = public_key.fingerprint(HashAlg::Sha256).to_string();
        let (key_type, displayed_key, identity) = if let Some(cert) = key.certificate() {
            (
                cert.algorithm().to_certificate_type(),
                cert.to_openssh().ok(),
                blob_fingerprint(&cert.to_bytes()?),
            )
        } else {
            (
                public_key.algorithm().to_string(),
                public_key.to_openssh().ok(),
                fingerprint.clone(),
            )
        };
        if !self.verify {
            return Ok(true);
        }
        if let Some(accepted) = self.accepted.lock().unwrap().as_ref() {
            return Ok(accepted == &identity);
        }
        let mut mismatch = None;
        for known in self.known_hosts.iter() {
            if !known.corresponds_to(&self.host, self.port) {
                continue;
            }
            let Some(expected) = known.fingerprint() else {
                continue;
            };
            if expected == fingerprint {
                *self.accepted.lock().unwrap() = Some(identity);
                return Ok(true);
            }
            if mismatch.is_none() && known.key_type.as_deref() == Some(key_type.as_str()) {
                mismatch = Some((&known.id, expected));
            }
        }
        if self.unattended {
            return Ok(false);
        }

        let request_id = format!("hostkey-{}", Uuid::new_v4());
        let (send, receive) = oneshot::channel();
        let (known_id, known_fingerprint) = mismatch.unzip();
        let event = TerminalEvent::HostKey {
            request: json!({
                "requestId": request_id,
                "sessionId": self.session_id,
                "bootEpoch": self.epoch,
                "hostname": self.host,
                "port": self.port,
                "status": if known_fingerprint.is_some() { "changed" } else { "unknown" },
                "keyType": key_type,
                "fingerprint": fingerprint,
                "knownFingerprint": known_fingerprint,
                "knownHostId": known_id.and_then(Option::as_ref),
                "publicKey": displayed_key,
            }),
        };
        {
            let state = self.window.state::<SshSessions>();
            let Ok(mut prompts) = state.prompts.lock() else {
                return Ok(false);
            };
            if self.handshake.has_changed().is_err() || self.output.send(event).is_err() {
                return Ok(false);
            }
            prompts.insert(
                request_id.clone(),
                PendingHostKey {
                    owner: self.window.label().into(),
                    session_id: self.session_id.clone(),
                    output: self.output.clone(),
                    decision: send,
                },
            );
        }
        let prompt = HostPrompt {
            window: &self.window,
            id: &request_id,
        };
        let accepted = tokio::select! {
            reply = timeout(Duration::from_secs(120), receive) => {
                reply.is_ok_and(|result| result.unwrap_or(false))
            }
            _ = self.handshake.changed() => false,
        };
        drop(prompt);
        if accepted {
            *self.accepted.lock().unwrap() = Some(identity);
        }
        Ok(accepted)
    }
}

struct HostPrompt<'a> {
    window: &'a WebviewWindow,
    id: &'a str,
}

impl Drop for HostPrompt<'_> {
    fn drop(&mut self) {
        let pending = self
            .window
            .state::<SshSessions>()
            .prompts
            .lock()
            .ok()
            .and_then(|mut prompts| prompts.remove(self.id));
        if let Some(pending) = pending {
            pending.cancel(self.id);
        }
    }
}

#[tauri::command]
pub fn respond_host_key(window: WebviewWindow, request_id: &str, accept: bool) -> Value {
    let state = window.state::<SshSessions>();
    let accepted = state
        .prompts
        .lock()
        .ok()
        .and_then(|mut prompts| {
            let pending = prompts.get(request_id)?;
            if pending.owner != window.label() {
                return None;
            }
            prompts.remove(request_id)
        })
        .is_some_and(|pending| pending.decision.send(accept).is_ok());
    if accepted {
        json!({ "success": true })
    } else {
        json!({ "success": false, "error": "Request not found" })
    }
}

fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

struct TestRegistration {
    window: WebviewWindow,
    key: (String, String),
}

impl Drop for TestRegistration {
    fn drop(&mut self) {
        if let Ok(mut tests) = self.window.state::<SshSessions>().connection_tests.lock() {
            tests.remove(&self.key);
        }
    }
}

#[tauri::command]
pub async fn test_ssh_connection(
    window: WebviewWindow,
    options: SshOptions,
    output: RendererChannel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    options.validate()?;
    let id = options.session_id.clone();
    let key = (window.label().to_owned(), id.clone());
    let (stop, mut stopping) = watch::channel(false);
    {
        let state = window.state::<SshSessions>();
        let mut tests = state.connection_tests.lock().map_err(message)?;
        if tests.contains_key(&key) {
            return Err("SSH connection test is already running".into());
        }
        tests.insert(key.clone(), stop);
    }
    let _registration = TestRegistration {
        window: window.clone(),
        key,
    };
    let transport = tokio::select! {
        result = authenticate(window, options, output, "test") => result?,
        _ = stopping.wait_for(|stop| *stop) => return Err("SSH connection test cancelled".into()),
    };
    let _ = timeout(
        Duration::from_secs(1),
        transport
            .connection
            .disconnect(russh::Disconnect::ByApplication, "", "en"),
    )
    .await;
    Ok(id)
}

#[tauri::command]
pub fn cancel_ssh_test(window: WebviewWindow, session_id: String) -> Value {
    let state = window.state::<SshSessions>();
    if let Ok(tests) = state.connection_tests.lock()
        && let Some(test) = tests.get(&(window.label().to_owned(), session_id))
    {
        test.send_replace(true);
    }
    json!({"success": true})
}

async fn shell_channel(
    transport: &Transport,
    mut env: HashMap<String, String>,
    cols: Option<u16>,
    rows: Option<u16>,
) -> Result<(Channel<client::Msg>, Option<agent::forwarding::Lease>), String> {
    let dimensions = terminal::size(cols.unwrap_or(80), rows.unwrap_or(24))?;
    let mut channel = transport
        .connection
        .channel_open_session()
        .await
        .map_err(message)?;
    let forwarding = transport
        .forwarding
        .request(&mut channel, transport.connection.agent_session_binding())
        .await;
    let term = env
        .remove("TERM")
        .unwrap_or_else(|| "xterm-256color".into());
    if !transport.single_channel {
        for (name, value) in env {
            channel.set_env(false, name, value).await.map_err(message)?;
        }
    }
    channel
        .request_pty(
            false,
            &term,
            dimensions.cols.into(),
            dimensions.rows.into(),
            0,
            0,
            &[],
        )
        .await
        .map_err(message)?;
    if let Some(display) = &transport.x11 {
        display.request(&mut channel).await?;
    }
    channel.request_shell(true).await.map_err(message)?;
    Ok((channel, forwarding))
}

async fn open_shell(
    window: WebviewWindow,
    options: SshOptions,
    output: RendererChannel<TerminalEvent>,
) -> Result<
    (
        Arc<Transport>,
        Channel<client::Msg>,
        Option<agent::forwarding::Lease>,
    ),
    String,
> {
    let source_id = options.extra.get("sourceSessionId").and_then(Value::as_str);
    let reuse = options
        .extra
        .get("reuseTransport")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let popup_owner = source_id.and_then(|id| {
        window
            .state::<crate::terminal_popup::TerminalPopups>()
            .reuse_owner(window.label(), id)
    });
    let owner = popup_owner.as_deref().unwrap_or_else(|| window.label());
    if reuse && !options.x11_requested()
        && let Some(source_id) = source_id
        && let Some(source) = window.state::<SshSessions>().get(owner, source_id)
        && !*source.stop.borrow()
        && let Some(transport) = source.transport.get()
        && transport.matches(&options)
        && !transport.connection.is_closed()
        && !transport.single_channel
        && transport.x11.is_none()
        && let Ok(Ok((channel, forwarding))) = timeout(
            Duration::from_millis(options.ssh_auth_ready_timeout_ms.unwrap_or(30_000)),
            shell_channel(transport, options.env.clone(), options.cols, options.rows),
        )
        .await
    {
        return Ok((Arc::clone(transport), channel, forwarding));
    }
    if reuse && !options.x11_requested()
        && options.extra.get("singleChannelSsh").and_then(Value::as_bool) != Some(true)
        && let Some(source_id) = source_id
    {
        let _ = output.send(TerminalEvent::ConnectionReuseFallback {
            session_id: options.session_id.clone(), source_session_id: source_id.into(),
        });
    }
    let mut options = options;
    let env = std::mem::take(&mut options.env);
    let (cols, rows) = (options.cols, options.rows);
    let transport = authenticate(window, options, output, "terminal").await?;
    let x11_guard = transport.x11.as_ref().map(|display| display.guard());
    let (channel, forwarding) = timeout(
        Duration::from_secs(20),
        shell_channel(&transport, env, cols, rows),
    )
    .await
    .map_err(|_| "SSH terminal channel timed out")??;
    if let Some(guard) = x11_guard {
        guard.disarm();
    }
    Ok((transport, channel, forwarding))
}

struct Registration {
    window: WebviewWindow,
    id: String,
    session: Arc<RemoteSession>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.session.output.close();
        if let Ok(mut sessions) = self.window.state::<SshSessions>().sessions.lock()
            && sessions
                .get(&self.id)
                .is_some_and(|current| Arc::ptr_eq(current, &self.session))
        {
            sessions.remove(&self.id);
        }
        self.session.stopped.send_replace(true);
    }
}

fn register_terminal(
    window: &WebviewWindow,
    options: &SshOptions,
    output: RendererChannel<TerminalEvent>,
    command: &'static str,
) -> Result<
    (
        Registration,
        mpsc::Receiver<RemoteInput>,
        watch::Receiver<bool>,
    ),
    String,
> {
    let (input, writes) = mpsc::channel(128);
    let (stop, closing) = watch::channel(false);
    let (stopped, _) = watch::channel(false);
    let session = Arc::new(RemoteSession {
        owner: window.label().into(),
        start_command: command,
        epoch: options.boot_epoch,
        input,
        stop,
        stopped,
        output: OutputFlow::new(window.label(), output, command),
        transport: OnceLock::new(),
        shell_pid: std::sync::atomic::AtomicU32::new(0),
        cwd_probe: tokio::sync::Mutex::new(()),
        system_commands: tokio::sync::Mutex::default(),
        tmux: system::tmux::TmuxCache::default(),
        sudo_password: options
            .sudo_autofill_password
            .clone()
            .filter(|value| !value.is_empty()),
    });
    let id = options.session_id.clone();
    {
        let state: State<'_, SshSessions> = window.state();
        let mut sessions = state.sessions.lock().map_err(message)?;
        if let Some(previous) = sessions.get(&id) {
            if previous.epoch >= options.boot_epoch
                || previous.owner != window.label()
                || !previous.output.accepts(window.label())
            {
                return Err("SSH session superseded by an existing session".into());
            }
            previous.stop.send_replace(true);
        }
        sessions.insert(id.clone(), Arc::clone(&session));
    }
    let registration = Registration {
        window: window.clone(),
        id,
        session,
    };
    Ok((registration, writes, closing))
}

#[tauri::command]
pub async fn start_ssh(
    window: WebviewWindow,
    options: SshOptions,
    output: RendererChannel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    options.validate()?;
    let (registration, mut writes, mut closing) =
        register_terminal(&window, &options, output.clone(), "start_ssh")?;
    let session = Arc::clone(&registration.session);
    let id = registration.id.clone();
    let mut modem = terminal::zmodem::Filter::new(
        window.app_handle().clone(),
        Arc::clone(&session.output),
        id.clone(),
        true,
    );
    let (transport, channel, forwarding) = tokio::select! {
        result = open_shell(window, options, output.clone()) => result?,
        _ = closing.wait_for(|stop| *stop) => return Err("SSH connection cancelled".into()),
    };
    let x11_guard = transport.x11.as_ref().map(|display| display.guard());
    let _ = session.transport.set(transport);
    let session_id = id.clone();
    tauri::async_runtime::spawn(async move {
        let (mut reader, writer) = channel.split();
        let output_task = async {
            let shared_writer = &writer;
            let mut wire = move |bytes: Vec<u8>| async move {
                shared_writer.data_bytes(bytes).await.map_err(message)
            };
            let mut pending = Vec::new();
            let mut exit_code = None;
            loop {
                if !session.output.readable() && !modem.active() {
                    session.output.changed().await;
                    continue;
                }
                let visible = tokio::select! {
                    _ = modem.wake() => modem.tick(&mut wire).await,
                    result = reader.wait() => match result {
                        Some(ChannelMsg::Data { data }) | Some(ChannelMsg::ExtendedData { data, .. }) => {
                            modem.consume(&data, &mut wire).await
                        }
                        Some(ChannelMsg::ExitStatus { exit_status }) => { exit_code = Some(exit_status); continue; }
                        Some(ChannelMsg::Close) | None => break,
                        _ => continue,
                    },
                };
                pending.extend(visible);
                let text = terminal::decode(&mut pending, false);
                if !text.is_empty() && session.output.send_async(text).await.is_err() {
                    break;
                }
            }
            pending.extend(modem.finish());
            if !pending.is_empty() {
                let _ = session
                    .output
                    .send_async(terminal::decode(&mut pending, true))
                    .await;
            }
            exit_code
        };
        let input_task = async {
            while let Some(input) = writes.recv().await {
                let result = match input {
                    RemoteInput::Write(bytes) => writer.data_bytes(bytes).await,
                    RemoteInput::Resize(cols, rows) => {
                        writer.window_change(cols.into(), rows.into(), 0, 0).await
                    }
                };
                if result.is_err() {
                    break;
                }
            }
        };
        let (exit_code, reason) = tokio::select! {
            code = output_task => (code, "exited"),
            _ = closing.wait_for(|stop| *stop) => (None, "closed"),
            _ = input_task => (None, "exited"),
        };
        session.stop.send_replace(true);
        session.output.close();
        drop(forwarding);
        drop(x11_guard);
        let _ = timeout(Duration::from_secs(2), writer.close()).await;
        let _ = session.output.event(TerminalEvent::Exit {
            session_id,
            exit_code,
            reason,
        });
        drop(registration);
    });
    Ok(id)
}
