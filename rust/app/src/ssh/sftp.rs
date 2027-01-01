use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use encoding_rs::GB18030;
use russh::{ChannelMsg, Disconnect};
use russh_sftp::client::{SftpSession, error::Error as SftpError};
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::ipc::Channel;
use tauri::{Emitter, Manager, State, WebviewWindow};
use tokio::io::AsyncReadExt;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{SshOptions, SshSessions, TerminalEvent, Transport, authenticate, message};

pub mod archive;
#[cfg(any(windows, target_os = "macos"))]
pub(crate) mod agent_transfer;
pub(crate) mod external_edits;
mod scp;
mod sudo;
pub mod transfers;
#[cfg(all(test, target_os = "macos"))]
mod openssh_tests;

const READ_LIMIT: u64 = 10 * 1024 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileProtocol {
    Auto,
    Sftp,
    Scp,
}

impl FileProtocol {
    pub(super) fn parse(value: Option<&str>) -> Self {
        match value.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
            Some("sftp") => Self::Sftp,
            Some("scp") => Self::Scp,
            _ => Self::Auto,
        }
    }
}

#[derive(Default)]
pub struct SftpSessions {
    connections: Mutex<HashMap<String, SessionEntry>>,
    openings: Mutex<HashMap<String, CancellationToken>>,
}

struct SessionEntry {
    connection: Arc<SftpConnection>,
    leases: HashSet<String>,
    closing: bool,
}

impl SftpSessions {
    // Start tracking the window before the first await. A detached window can
    // be destroyed while authentication or the subsystem request is pending.
    fn opening(&self, owner: &str) -> CancellationToken {
        self.openings
            .lock()
            .unwrap()
            .entry(owner.into())
            .or_default()
            .clone()
    }

    fn insert(
        &self,
        opening: &CancellationToken,
        id: String,
        connection: SftpConnection,
    ) -> Result<(), String> {
        let mut connections = self.connections.lock().map_err(message)?;
        // An open that won select! just before removal must not reinsert a
        // session after the window's cleanup pass.
        if opening.is_cancelled() {
            return Err("The SFTP window was closed".into());
        }
        connections.insert(
            id,
            SessionEntry {
                connection: Arc::new(connection),
                leases: HashSet::new(),
                closing: false,
            },
        );
        Ok(())
    }

    #[cfg(windows)]
    pub(super) fn editor_transport(&self, owner: &str, id: &str) -> Option<Arc<Transport>> {
        self.get(owner, id).ok().map(|session| session.ssh.clone())
    }

    #[cfg(windows)]
    pub(super) fn find_editor_transport(&self, owner: &str, matches: impl Fn(&Transport) -> bool) -> Option<Arc<Transport>> {
        self.connections.lock().ok()?.values()
            .filter(|entry| !entry.closing && entry.connection.owner == owner)
            .map(|entry| &entry.connection.ssh)
            .find(|transport| matches(transport))
            .cloned()
    }

    fn get(&self, owner: &str, id: &str) -> Result<Arc<SftpConnection>, String> {
        self.connections
            .lock()
            .map_err(message)?
            .get(id)
            .filter(|entry| entry.connection.owner == owner)
            .map(|entry| entry.connection.clone())
            .ok_or_else(|| "SFTP session not found".into())
    }

    fn release_lease(
        &self,
        owner: &str,
        id: &str,
        lease: &str,
    ) -> Result<Option<Arc<SftpConnection>>, String> {
        let mut connections = self.connections.lock().map_err(message)?;
        let entry = connections
            .get_mut(id)
            .filter(|entry| entry.connection.owner == owner)
            .ok_or("SFTP session not found")?;
        if entry.leases.remove(lease) && entry.closing && entry.leases.is_empty() {
            Ok(connections.remove(id).map(|entry| entry.connection))
        } else {
            Ok(None)
        }
    }

    pub fn remove_window(&self, label: &str) {
        let mut openings = self.openings.lock().unwrap();
        if let Some(token) = openings.remove(label) {
            token.cancel();
        }
        self.connections
            .lock()
            .unwrap()
            .retain(|_, entry| entry.connection.owner != label);
    }
}

struct SftpConnection {
    owner: String,
    ssh: Arc<Transport>,
    sftp: Option<SftpSession>,
    sudo: bool,
    gb18030: AtomicBool,
}

impl SftpConnection {
    fn sftp(&self) -> Result<&SftpSession, String> {
        self.sftp
            .as_ref()
            .ok_or_else(|| "This connection uses SCP".into())
    }

    fn is_scp(&self) -> bool {
        self.sftp.is_none()
    }

    async fn close(&self) {
        if let Some(sftp) = &self.sftp {
            let _ = timeout(Duration::from_secs(3), sftp.close()).await;
        }
        if Arc::strong_count(&self.ssh) == 1 {
            let _ = timeout(
                Duration::from_secs(2),
                self.ssh
                    .connection
                    .disconnect(Disconnect::ByApplication, "", "en"),
            )
            .await;
        }
    }
}

#[tauri::command]
pub async fn open_sftp(
    window: WebviewWindow,
    options: SshOptions,
    output: Channel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    options.validate()?;
    let sudo = (options.extra.get("sudo").and_then(Value::as_bool) == Some(true))
        .then(|| options.password.clone().unwrap_or_default());
    check_sudo_protocol(sudo.is_some(), FileProtocol::parse(options.extra.get("fileProtocol").and_then(Value::as_str)))?;
    let session_id = options.session_id.clone();
    let hostname = options.hostname.clone();
    let opening = window.state::<SftpSessions>().opening(window.label());
    let ssh = tokio::select! {
        biased;
        _ = opening.cancelled() => return Err("The SFTP window was closed".into()),
        result = authenticate(window.clone(), options, output.clone(), "sftp") => result?,
    };
    let protocol = ssh.file_protocol;
    register(window, &opening, ssh, protocol, sudo.as_deref())
        .await
        .inspect_err(|error| {
            let _ = output.send(TerminalEvent::SftpProgress {
                request: json!({
                    "sessionId": session_id, "label": hostname, "status": "error", "detail": error,
                }),
            });
        })
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct SftpEndpoint {
    hostname: Option<String>,
    username: Option<String>,
    port: Option<u16>,
    proxy: Option<super::proxy::Proxy>,
    jump_hosts: Vec<Value>,
    check_route: bool,
    #[serde(flatten)]
    algorithms: super::algorithms::Settings,
    check_algorithms: bool,
}

#[tauri::command]
pub async fn open_sftp_for_session(
    window: WebviewWindow,
    session_id: String,
    expected_endpoint: Option<SftpEndpoint>,
    file_protocol: Option<String>,
    sudo: Option<bool>,
    password: Option<String>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let opening = window.state::<SftpSessions>().opening(window.label());
    let terminal = window
        .state::<SshSessions>()
        .get(window.label(), &session_id)
        .ok_or("The requested terminal connection is no longer available")?;
    let transport = terminal
        .transport
        .get()
        .filter(|_| !*terminal.stop.borrow())
        .cloned()
        .ok_or("The requested terminal connection is no longer available")?;
    if transport.single_channel {
        return Err("This host requires a separate connection for file transfer".into());
    }
    let endpoint = expected_endpoint.unwrap_or_default();
    if endpoint
        .hostname
        .is_some_and(|hostname| !hostname.eq_ignore_ascii_case(&transport.hostname))
        || endpoint
            .username
            .is_some_and(|username| username != transport.username)
        || endpoint.port.is_some_and(|port| port != transport.port)
        || endpoint.check_algorithms && endpoint.algorithms != transport.algorithms
        || endpoint.check_route
            && super::route::fingerprint(endpoint.proxy.as_ref(), &endpoint.jump_hosts).as_ref()
                != transport.route.as_ref()
    {
        return Err("The requested terminal connection does not match the SFTP endpoint".into());
    }
    let protocol = file_protocol
        .as_deref()
        .map(|name| FileProtocol::parse(Some(name)))
        .unwrap_or(transport.file_protocol);
    let elevated = (sudo == Some(true)).then(|| password.as_deref().or(terminal.sudo_password.as_deref()).unwrap_or_default());
    register(window, &opening, transport, protocol, elevated).await
}

fn check_sudo_protocol(elevated: bool, protocol: FileProtocol) -> Result<(), String> {
    if elevated && protocol == FileProtocol::Scp {
        return Err("Sudo Mode is not supported with File Protocol set to SCP. Disable Sudo Mode or use Auto/SFTP.".into());
    }
    Ok(())
}

async fn register(
    window: WebviewWindow,
    opening: &CancellationToken,
    ssh: Arc<Transport>,
    protocol: FileProtocol,
    sudo_password: Option<&str>,
) -> Result<String, String> {
    let owner = window.label().to_owned();
    let sftp = tokio::select! {
        biased;
        _ = opening.cancelled() => return Err("The SFTP window was closed".into()),
        result = open_file_backend(&ssh, protocol, sudo_password) => result?,
    };
    let id = uuid::Uuid::new_v4().to_string();
    let connection = SftpConnection {
        owner,
        ssh,
        sftp,
        sudo: sudo_password.is_some(),
        gb18030: AtomicBool::new(false),
    };
    window
        .state::<SftpSessions>()
        .insert(opening, id.clone(), connection)?;
    Ok(id)
}

async fn open_file_backend(
    ssh: &Transport,
    protocol: FileProtocol,
    sudo_password: Option<&str>,
) -> Result<Option<SftpSession>, String> {
    check_sudo_protocol(sudo_password.is_some(), protocol)?;
    if let Some(password) = sudo_password {
        return sudo::open(ssh, password).await.map(Some);
    }
    if protocol == FileProtocol::Scp {
        scp::probe(ssh).await?;
        return Ok(None);
    }
    match open_subsystem(ssh).await {
        Ok(sftp) => Ok(Some(sftp)),
        Err(error) if protocol == FileProtocol::Auto && !ssh.single_channel => {
            scp::probe(ssh).await.map_err(|scp| {
                format!("SFTP unavailable ({error}); SCP fallback failed ({scp})")
            })?;
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

async fn open_subsystem(ssh: &Transport) -> Result<SftpSession, String> {
    timeout(Duration::from_secs(20), async {
        let mut channel = ssh
            .connection
            .channel_open_session()
            .await
            .map_err(message)?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(message)?;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => break,
                Some(ChannelMsg::Failure | ChannelMsg::Close) | None => {
                    let _ = channel.close().await;
                    return Err("The server refused the SFTP subsystem".into());
                }
                _ => {}
            }
        }
        SftpSession::new(channel.into_stream())
            .await
            .map_err(message)
    })
    .await
    .map_err(|_| "SFTP subsystem timed out")?
}

#[tauri::command]
pub async fn close_sftp(window: WebviewWindow, sftp_id: String) -> Result<Value, String> {
    for event in window
        .state::<external_edits::ExternalEdits>()
        .release(window.label(), Some(&sftp_id))
    {
        let _ = window.emit("netcatty:filewatch:stopped", event);
    }
    let connection = {
        let sessions: State<'_, SftpSessions> = window.state();
        let mut connections = sessions.connections.lock().map_err(message)?;
        if let Some(entry) = connections.get_mut(&sftp_id) {
            if entry.connection.owner != window.label() {
                return Err("Wrong SFTP session owner".into());
            }
            if !entry.leases.is_empty() {
                entry.closing = true;
                return Ok(
                    json!({ "success": true, "deferred": true, "leaseCount": entry.leases.len() }),
                );
            }
        }
        connections.remove(&sftp_id).map(|entry| entry.connection)
    };
    if let Some(connection) = connection.and_then(|connection| Arc::try_unwrap(connection).ok()) {
        connection.close().await;
    }
    Ok(json!({ "success": true, "deferred": false }))
}

#[tauri::command]
pub fn retain_sftp_transfer_session(
    window: WebviewWindow,
    sftp_id: String,
    lease_id: String,
) -> Result<Value, String> {
    if lease_id.is_empty() {
        return Ok(json!({ "success": false, "reason": "Missing lease ID" }));
    }
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let list = window.state::<SftpSessions>();
    let mut connections = list.connections.lock().map_err(message)?;
    let Some(entry) = connections
        .get_mut(&sftp_id)
        .filter(|entry| entry.connection.owner == window.label())
    else {
        return Ok(json!({ "success": false, "reason": "SFTP session not found" }));
    };
    entry.leases.insert(lease_id);
    Ok(json!({ "success": true }))
}

#[tauri::command]
pub async fn release_sftp_transfer_session(
    window: WebviewWindow,
    sftp_id: String,
    lease_id: String,
) -> Result<Value, String> {
    let list = window.state::<SftpSessions>();
    let connection = match list.release_lease(window.label(), &sftp_id, &lease_id) {
        Ok(connection) => connection,
        Err(reason) => return Ok(json!({ "success": false, "reason": reason })),
    };
    if let Some(connection) = connection.and_then(|connection| Arc::try_unwrap(connection).ok()) {
        connection.close().await;
    }
    Ok(json!({ "success": true }))
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
enum FilenameEncoding {
    Auto,
    Utf8,
    Gb18030,
}

impl FilenameEncoding {
    fn use_gb18030(&self, previous: &AtomicBool) -> bool {
        match self {
            Self::Auto => previous.load(Ordering::Acquire),
            Self::Utf8 => false,
            Self::Gb18030 => true,
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    Home,
    List {
        path: String,
    },
    Realpath {
        path: String,
    },
    Stat {
        path: String,
        follow: bool,
    },
    Read {
        path: String,
        binary: bool,
    },
    WriteText {
        path: String,
        content: String,
    },
    CreateEmpty {
        path: String,
    },
    WriteBinary {
        path: String,
        content: Vec<u8>,
    },
    Mkdir {
        path: String,
    },
    Delete {
        path: String,
        expected_type: Option<String>,
    },
    Rename {
        old_path: String,
        new_path: String,
    },
    Chmod {
        path: String,
        mode: String,
    },
}

fn file_kind(metadata: &FileAttributes) -> &'static str {
    if metadata.is_symlink() {
        "symlink"
    } else if metadata.is_dir() {
        "directory"
    } else {
        "file"
    }
}

fn metadata(name: String, attrs: FileAttributes, listing: bool) -> Value {
    let permissions = attrs.permissions.map(|mode| {
        if listing {
            attrs.permissions().to_string()
        } else {
            format!("{:o}", mode & 0o777)
        }
    });
    json!({
        "name": name,
        "type": file_kind(&attrs),
        "size": attrs.size.unwrap_or_default(),
        "lastModified": u64::from(attrs.mtime.unwrap_or_default()) * 1000,
        "permissions": permissions,
        "owner": attrs.user.or_else(|| attrs.uid.map(|id| id.to_string())),
        "group": attrs.group.or_else(|| attrs.gid.map(|id| id.to_string())),
    })
}

fn path_bytes(path: &str, gb18030: bool) -> SftpString {
    if gb18030 {
        GB18030.encode(path).0.into_owned().into()
    } else {
        path.into()
    }
}

fn path_text(path: &SftpString, gb18030: bool) -> String {
    if gb18030 {
        GB18030
            .decode_without_bom_handling(path.as_bytes())
            .0
            .into_owned()
    } else {
        path.to_string_lossy().into_owned()
    }
}

fn original_path(path: &str) -> &str {
    if path.is_empty() { "." } else { path }
}

fn missing(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::NoSuchFile)
}

// Keep the native request deadline and map dropped browse requests to the
// same session-loss errors as the renderer. Do not retry mutations here.
fn browse_interruption(error: &SftpError) -> Option<&'static str> {
    match error {
        SftpError::Timeout => Some("The SFTP operation timed out"),
        SftpError::Status(status)
            if matches!(status.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost) =>
        {
            Some("SFTP channel closed")
        }
        SftpError::UnexpectedBehavior(reason)
            if reason == "sender dropped" || reason == "session closed" =>
        {
            Some("SFTP channel closed")
        }
        _ => None,
    }
}

fn browse_error(error: SftpError) -> String {
    browse_interruption(&error).map(str::to_owned).unwrap_or_else(|| message(error))
}

fn filename_encoding(encoding: Option<&str>) -> Result<FilenameEncoding, String> {
    Ok(match encoding {
        Some("utf-8") => FilenameEncoding::Utf8,
        Some("gb18030") => FilenameEncoding::Gb18030,
        None | Some("auto") => FilenameEncoding::Auto,
        Some(_) => return Err("Unknown SFTP filename encoding".into()),
    })
}

#[tauri::command]
pub async fn operate_sftp(
    window: WebviewWindow,
    sftp_id: String,
    operation: Operation,
    encoding: Option<String>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let connection = window
        .state::<SftpSessions>()
        .get(window.label(), &sftp_id)?;
    let encoding = filename_encoding(encoding.as_deref())?;
    operate_connection(&connection, operation, encoding).await
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) enum ScopedRead {
    List(String),
    Read(String),
    Stat(String),
    Home,
}

#[cfg(any(windows, target_os = "macos"))]
impl ScopedRead {
    pub(crate) fn from_tool(tool: &str, path: Option<&str>) -> Result<Self, String> {
        let required = || {
            path.filter(|path| !path.is_empty() && path.len() <= 4096 && !path.contains('\0'))
                .map(str::to_owned)
                .ok_or_else(|| "A valid remote path is required".to_owned())
        };
        match tool {
            "list" => Ok(Self::List(if path.is_none() {
                ".".into()
            } else {
                required()?
            })),
            "read" | "read_file" => Ok(Self::Read(required()?)),
            "stat" => Ok(Self::Stat(required()?)),
            "home" => Ok(Self::Home),
            _ => Err("The requested SFTP read operation is unavailable".into()),
        }
    }

    pub(crate) fn path(&self) -> Option<&str> {
        match self {
            Self::List(path) | Self::Read(path) | Self::Stat(path) => Some(path),
            Self::Home => None,
        }
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn scoped_read(
    app: &tauri::AppHandle,
    origin: &str,
    id: &str,
    operation: ScopedRead,
) -> Result<Value, String> {
    timeout(
        Duration::from_secs(20),
        read_scoped_transport(app, origin, id, operation),
    )
    .await
    .map_err(|_| "The SFTP operation timed out")?
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) struct ScopedTransport {
    owner: String,
    transport: Arc<Transport>,
    protocol: FileProtocol,
}

#[cfg(any(windows, target_os = "macos"))]
impl ScopedTransport {
    pub(crate) fn matches(&self, other: &Self) -> bool {
        self.owner == other.owner
            && self.protocol == other.protocol
            && Arc::ptr_eq(&self.transport, &other.transport)
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) fn scoped_transport(
    app: &tauri::AppHandle,
    origin: &str,
    id: &str,
) -> Result<ScopedTransport, String> {
    let ssh = app.state::<SshSessions>();
    let sftp = app.state::<SftpSessions>();
    let windows = app.webview_windows();
    std::iter::once(origin)
        .chain(
            windows
                .keys()
                .filter(|label| origin == "main" && label.starts_with("session-window-"))
                .map(String::as_str),
        )
        .find_map(|owner| {
            let (transport, protocol) = ssh
                .get(owner, id)
                .and_then(|session| {
                    session
                        .transport
                        .get()
                        .filter(|_| !*session.stop.borrow())
                        .map(|transport| (transport.clone(), transport.file_protocol))
                })
                .or_else(|| {
                    let sessions = sftp.connections.lock().ok()?;
                    sessions
                        .get(id)
                        .filter(|entry| !entry.closing && entry.connection.owner == owner)
                        .map(|entry| {
                            let connection = &entry.connection;
                            let protocol = if connection.is_scp() {
                                FileProtocol::Scp
                            } else {
                                FileProtocol::Sftp
                            };
                            (connection.ssh.clone(), protocol)
                        })
                })?;
            Some(ScopedTransport {
                owner: owner.into(),
                transport,
                protocol,
            })
        })
        .ok_or_else(|| "The requested SFTP transport is unavailable".into())
}

#[cfg(any(windows, target_os = "macos"))]
async fn scoped_connection(target: &ScopedTransport) -> Result<SftpConnection, String> {
    let sftp = open_file_backend(&target.transport, target.protocol, None).await?;
    Ok(SftpConnection {
        owner: target.owner.clone(),
        ssh: target.transport.clone(),
        sftp,
        sudo: false,
        gb18030: AtomicBool::new(target.transport.agent_sftp_gb18030.load(Ordering::Acquire)),
    })
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn scoped_mutate(
    app: &tauri::AppHandle,
    origin: &str,
    id: &str,
    target: &ScopedTransport,
    operation: Operation,
    authorize: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    timeout(Duration::from_secs(20), async {
        let connection = scoped_connection(target).await?;
        let result = async {
            authorize()?;
            app.state::<crate::app_lock::AppLock>().require_unlocked()?;
            if !target.matches(&scoped_transport(app, origin, id)?) {
                return Err("The approved SFTP connection changed".into());
            }
            operate_connection(&connection, operation, FilenameEncoding::Auto).await?;
            Ok(())
        }
        .await;
        connection.close().await;
        result
    })
    .await
    .map_err(|_| "The SFTP operation timed out")?
}

#[cfg(any(windows, target_os = "macos"))]
async fn read_scoped_transport(
    app: &tauri::AppHandle,
    origin: &str,
    id: &str,
    operation: ScopedRead,
) -> Result<Value, String> {
    let target = scoped_transport(app, origin, id)?;
    app.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let connection = scoped_connection(&target).await?;
    let result = match operation {
        ScopedRead::List(path) => {
            operate_connection(&connection, Operation::List { path }, FilenameEncoding::Auto)
                .await
                .map(|entries| json!({"ok":true,"entries":entries}))
        }
        ScopedRead::Read(path) => operate_connection(
            &connection,
            Operation::Read {
                path: path.clone(),
                binary: false,
            },
            FilenameEncoding::Auto,
        )
        .await
        .map(|content| json!({"ok":true,"path":path,"content":content})),
        ScopedRead::Stat(path) => operate_connection(
            &connection,
            Operation::Stat { path, follow: true },
            FilenameEncoding::Auto,
        )
        .await
        .map(|stat| json!({"ok":true,"stat":stat})),
        ScopedRead::Home => operate_connection(&connection, Operation::Home, FilenameEncoding::Auto)
            .await
            .and_then(|home| {
                if home["success"] == true {
                    Ok(json!({"ok":true,"homeDir":home["homeDir"]}))
                } else {
                    Err(home["error"].as_str().unwrap_or("Could not determine home directory").into())
                }
            }),
    };
    connection
        .ssh
        .agent_sftp_gb18030
        .store(connection.gb18030.load(Ordering::Acquire), Ordering::Release);
    connection.close().await;
    result
}

async fn read_file(
    sftp: &SftpSession,
    path: SftpString,
    binary: bool,
    limit: u64,
) -> Result<Value, String> {
    let attrs = sftp.metadata(path.clone()).await.map_err(message)?;
    if attrs.size.is_some_and(|size| size > limit) {
        return Err("Remote file is too large for the editor".into());
    }
    let file = sftp.open(path).await.map_err(message)?;
    let mut bytes = Vec::new();
    file.take(limit + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(message)?;
    if bytes.len() as u64 > limit {
        return Err("Remote file is too large for the editor".into());
    }
    Ok(if binary {
        json!(bytes)
    } else {
        json!(String::from_utf8_lossy(&bytes))
    })
}

async fn operate_connection(
    connection: &SftpConnection,
    operation: Operation,
    encoding: FilenameEncoding,
) -> Result<Value, String> {
    if connection.is_scp() {
        return scp::operate(connection, operation, &encoding).await;
    }
    operate_subsystem(connection.sftp()?, &connection.gb18030, operation, encoding).await
}

async fn operate_subsystem(
    sftp: &SftpSession,
    previous_encoding: &AtomicBool,
    operation: Operation,
    encoding: FilenameEncoding,
) -> Result<Value, String> {
    let mut gb18030 = encoding.use_gb18030(previous_encoding);
    match operation {
        Operation::Home => {
            let result = sftp.canonicalize(".").await;
            Ok(match result {
                Ok(path) => json!({ "success": true, "homeDir": path_text(&path, gb18030) }),
                Err(error) => json!({ "success": false, "error": error.to_string() }),
            })
        }
        Operation::Realpath { path } => {
            let real = sftp
                .canonicalize(path_bytes(original_path(&path), gb18030))
                .await
                .map_err(browse_error)?;
            Ok(json!(path_text(&real, gb18030)))
        }
        Operation::List { path } => {
            let entries = sftp
                .read_dir(path_bytes(original_path(&path), gb18030))
                .await
                .map_err(browse_error)?
                .map(|entry| (entry.file_name(), entry.metadata()))
                .collect::<Vec<_>>();
            if matches!(encoding, FilenameEncoding::Auto) {
                let invalid_utf8 = entries
                    .iter()
                    .any(|(path, _)| std::str::from_utf8(path.as_bytes()).is_err());
                let strong_utf8 = entries.iter().any(|(path, _)| {
                    path.as_bytes()
                        .iter()
                        .any(|byte| (0xe0..=0xf4).contains(byte))
                });
                if invalid_utf8 || strong_utf8 {
                    gb18030 = invalid_utf8;
                    previous_encoding.store(gb18030, Ordering::Release);
                }
            }
            let mut listing = Vec::with_capacity(entries.len());
            for (name, attrs) in entries {
                let name = path_text(&name, gb18030);
                let link_target = if attrs.is_symlink() {
                    let directory = original_path(&path).trim_end_matches('/');
                    let target = path_bytes(&format!("{directory}/{name}"), gb18030);
                    match sftp.metadata(target).await {
                        Ok(target) => Some(file_kind(&target)),
                        Err(error) => {
                            // A dangling or inaccessible link is local to this row.
                            // A dead transport would otherwise incur one timeout per link.
                            if let Some(reason) = browse_interruption(&error) {
                                return Err(reason.into());
                            }
                            None
                        }
                    }
                } else {
                    None
                };
                let mut entry = metadata(name, attrs, true);
                entry["linkTarget"] = json!(link_target);
                listing.push(entry);
            }
            Ok(Value::Array(listing))
        }
        Operation::Stat { path, follow } => {
            let encoded = path_bytes(&path, gb18030);
            let result = if follow {
                sftp.metadata(encoded).await
            } else {
                sftp.symlink_metadata(encoded).await
            };
            match result {
                Ok(info) => Ok(metadata(
                    path.rsplit('/').next().unwrap_or_default().into(),
                    info,
                    false,
                )),
                Err(error) if !follow && missing(&error) => Ok(Value::Null),
                Err(error) => Err(browse_error(error)),
            }
        }
        Operation::Read { path, binary } => {
            read_file(sftp, path_bytes(&path, gb18030), binary, READ_LIMIT).await
        }
        Operation::WriteText { path, content } => {
            let path = path_bytes(&path, gb18030);
            let mode = sftp
                .metadata(path.clone())
                .await
                .ok()
                .and_then(|before| before.permissions);
            sftp.write(path.clone(), content.replace("\r\n", "\n").as_bytes())
                .await
                .map_err(message)?;
            if let Some(mode) = mode {
                let attrs = FileAttributes {
                    permissions: Some(mode & 0o7777),
                    ..Default::default()
                };
                sftp.set_metadata(path, attrs).await.map_err(message)?;
            }
            Ok(json!(true))
        }
        Operation::CreateEmpty { path } => {
            use tokio::io::AsyncWriteExt;
            let mut file = sftp
                .open_with_flags(
                    path_bytes(&path, gb18030),
                    OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                )
                .await
                .map_err(message)?;
            file.shutdown().await.map_err(message)?;
            Ok(json!(true))
        }
        Operation::WriteBinary { path, content } => {
            sftp.write(path_bytes(&path, gb18030), &content)
                .await
                .map_err(message)?;
            Ok(json!(true))
        }
        Operation::Mkdir { path } => {
            sftp.create_dir(path_bytes(&path, gb18030))
                .await
                .map_err(message)?;
            Ok(json!(true))
        }
        Operation::Delete {
            path,
            expected_type,
        } => {
            let path = path_bytes(&path, gb18030);
            let attrs = sftp.symlink_metadata(path.clone()).await.map_err(message)?;
            if expected_type
                .as_deref()
                .is_some_and(|expected| expected != file_kind(&attrs))
            {
                return Err("Remote path type changed".into());
            }
            if attrs.is_dir() && !attrs.is_symlink() {
                sftp.remove_dir(path).await.map_err(message)?;
            } else {
                sftp.remove_file(path).await.map_err(message)?;
            }
            Ok(json!(true))
        }
        Operation::Rename { old_path, new_path } => {
            sftp.rename(
                path_bytes(&old_path, gb18030),
                path_bytes(&new_path, gb18030),
            )
            .await
            .map_err(message)?;
            Ok(json!(true))
        }
        Operation::Chmod { path, mode } => {
            let mode = u32::from_str_radix(mode.trim(), 8).map_err(message)?;
            if mode > 0o7777 {
                return Err("Invalid SFTP permissions".into());
            }
            let attrs = FileAttributes {
                permissions: Some(mode),
                ..Default::default()
            };
            sftp.set_metadata(path_bytes(&path, gb18030), attrs)
                .await
                .map_err(message)?;
            Ok(json!(true))
        }
    }
}

#[cfg(test)]
mod opening_tests {
    use super::*;

    #[test]
    fn window_close_cancels_only_its_pending_opens_and_allows_label_reuse() {
        let sessions = SftpSessions::default();
        let authenticating = sessions.opening("editor");
        let requesting_subsystem = sessions.opening("editor");
        let other = sessions.opening("main");
        sessions.remove_window("editor");
        assert!(authenticating.is_cancelled());
        assert!(requesting_subsystem.is_cancelled());
        assert!(!other.is_cancelled());
        let reopened = sessions.opening("editor");
        assert!(!reopened.is_cancelled());
        sessions.remove_window("editor");
        assert!(reopened.is_cancelled());
        sessions.remove_window("main");
        assert!(sessions.openings.lock().unwrap().is_empty());
    }
}
