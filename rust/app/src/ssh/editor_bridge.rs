use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use russh::{Channel, ChannelId, ChannelMsg, Pty, client, server};
use serde::Deserialize;
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::io::copy_bidirectional;
use tokio::task::JoinHandle;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{SshSessions, Transport, port_forward, sftp::SftpSessions};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(crate) struct Target {
    session_id: Option<String>,
    sftp_id: Option<String>,
    host_id: Option<String>,
    hostname: String,
    port: u16,
    username: String,
}

impl Default for Target {
    fn default() -> Self {
        Self {
            session_id: None,
            sftp_id: None,
            host_id: None,
            hostname: String::new(),
            port: 22,
            username: String::new(),
        }
    }
}

pub(crate) struct RegisteredTarget {
    transport: Weak<Transport>,
    owner: String,
    endpoint: port_forward::EndpointKey,
}

impl Target {
    fn matches(&self, transport: &Transport) -> bool {
        !self.hostname.trim().is_empty()
            && self
                .hostname
                .trim()
                .eq_ignore_ascii_case(&transport.hostname)
            && (if self.port == 0 { 22 } else { self.port }) == transport.port
            && (self.username.trim().is_empty()
                || self.username.trim() == transport.username.trim())
            && match (&self.host_id, &transport.host_id) {
                (Some(expected), Some(actual)) => expected == actual,
                _ => true,
            }
    }

    pub(crate) fn register(
        self,
        alias: &str,
        window: &WebviewWindow,
    ) -> Option<(String, RegisteredTarget)> {
        let sessions = window.state::<SshSessions>();
        let sftp = window.state::<SftpSessions>();
        let transport = self
            .session_id
            .as_ref()
            .and_then(|id| sessions.get(window.label(), id))
            .filter(|session| !*session.stop.borrow())
            .and_then(|session| session.transport.get().cloned())
            .filter(|transport| healthy(transport))
            .or_else(|| {
                self.sftp_id
                    .as_ref()
                    .and_then(|id| sftp.editor_transport(window.label(), id))
                    .filter(|transport| healthy(transport))
            })
            .or_else(|| {
                find_transport(&sessions, &sftp, window.label(), |transport| {
                    self.matches(transport)
                })
            })?;
        let alias = if self.matches(&transport) && self.username.trim() == transport.username.trim()
        {
            alias.to_owned()
        } else {
            canonical_alias(alias, &transport)
        };
        Some((
            alias,
            RegisteredTarget {
                transport: Arc::downgrade(&transport),
                owner: window.label().to_owned(),
                endpoint: transport.endpoint,
            },
        ))
    }
}

fn find_transport(
    sessions: &SshSessions,
    sftp: &SftpSessions,
    owner: &str,
    matches: impl Fn(&Transport) -> bool,
) -> Option<Arc<Transport>> {
    let matches = |transport: &Transport| healthy(transport) && matches(transport);
    let terminal = sessions.sessions.lock().ok().and_then(|sessions| {
        sessions
            .values()
            .filter(|session| session.output.accepts(owner) && !*session.stop.borrow())
            .filter_map(|session| session.transport.get())
            .find(|transport| matches(transport))
            .cloned()
    });
    terminal.or_else(|| sftp.find_editor_transport(owner, matches))
}

fn healthy(transport: &Transport) -> bool {
    !transport.connection.is_closed() && !transport.abort.is_cancelled()
}

fn canonical_alias(alias: &str, transport: &Transport) -> String {
    let label = alias.trim_end_matches(".netcatty");
    let label = label
        .rsplit_once('-')
        .filter(|(_, suffix)| {
            suffix.len() == 8 && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        })
        .map_or(label, |(label, _)| label);
    let endpoint = format!(
        "{}@{}:{}",
        transport.username.trim(),
        transport.hostname.trim().to_lowercase(),
        transport.port
    );
    let endpoint = if let Some(id) = transport
        .host_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
    {
        format!("host:{id}|{endpoint}")
    } else {
        endpoint
    };
    let hash = endpoint.encode_utf16().fold(0x811c9dc5_u32, |hash, unit| {
        (hash ^ u32::from(unit)).wrapping_mul(0x01000193)
    });
    let label = &label[..label.len().min(32)];
    let label = if label.is_empty() { "host" } else { label };
    format!("{label}-{hash:08x}.netcatty")
}

impl RegisteredTarget {
    pub(crate) fn connect(&self, app: &AppHandle) -> Option<Connection> {
        self.transport
            .upgrade()
            .filter(|transport| healthy(transport))
            .or_else(|| {
                find_transport(
                    &app.state::<SshSessions>(),
                    &app.state::<SftpSessions>(),
                    &self.owner,
                    |transport| transport.endpoint == self.endpoint,
                )
            })
            .map(|transport| Connection {
                transport,
                backwards: HashMap::new(),
            })
    }
}

pub(crate) struct Connection {
    transport: Arc<Transport>,
    backwards: HashMap<(String, u32), ReverseForward>,
}

struct ReverseForward {
    stop: CancellationToken,
    task: Option<JoinHandle<()>>,
}

impl Drop for ReverseForward {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

impl server::Handler for Connection {
    type Error = russh::Error;

    async fn auth_none(&mut self, _user: &str) -> Result<server::Auth, Self::Error> {
        // The local pipe handshake authenticated the helper before SSH began.
        Ok(server::Auth::Accept)
    }

    async fn channel_open_session(
        &mut self,
        local: Channel<server::Msg>,
        reply: server::ChannelOpenHandle,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let transport = self.transport.clone();
        let handle = session.handle();
        tokio::spawn(async move {
            if let Ok(Ok(remote)) =
                timeout(OPEN_TIMEOUT, transport.connection.channel_open_session()).await
            {
                reply.accept().await;
                relay_session(local, remote, handle).await;
            }
        });
        Ok(())
    }

    async fn channel_open_direct_tcpip(
        &mut self,
        local: Channel<server::Msg>,
        host: &str,
        port: u32,
        origin: &str,
        origin_port: u32,
        reply: server::ChannelOpenHandle,
        _session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        let transport = self.transport.clone();
        let host = host.to_owned();
        let origin = origin.to_owned();
        tokio::spawn(async move {
            if let Ok(Ok(remote)) = timeout(
                OPEN_TIMEOUT,
                transport
                    .connection
                    .channel_open_direct_tcpip(host, port, origin, origin_port),
            )
            .await
            {
                reply.accept().await;
                let _ =
                    copy_bidirectional(&mut local.into_stream(), &mut remote.into_stream()).await;
            }
        });
        Ok(())
    }

    async fn tcpip_forward(
        &mut self,
        address: &str,
        port: &mut u32,
        session: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        if self.backwards.contains_key(&(address.to_owned(), *port)) {
            return Ok(false);
        }
        let Ok(requested) = u16::try_from(*port) else {
            return Ok(false);
        };
        let stop = CancellationToken::new();
        let forwarded = port_forward::forward_to_editor(
            self.transport.clone(),
            session.handle(),
            address.into(),
            requested,
            stop.clone(),
        )
        .await;
        let Ok((bound, task)) = forwarded else {
            return Ok(false);
        };
        *port = u32::from(bound);
        self.backwards.insert(
            (address.into(), *port),
            ReverseForward {
                stop,
                task: Some(task),
            },
        );
        Ok(true)
    }

    async fn cancel_tcpip_forward(
        &mut self,
        address: &str,
        port: u32,
        _session: &mut server::Session,
    ) -> Result<bool, Self::Error> {
        let Some(mut forward) = self.backwards.remove(&(address.into(), port)) else {
            return Ok(false);
        };
        forward.stop.cancel();
        if let Some(task) = forward.task.take() {
            let _ = task.await;
        }
        Ok(true)
    }

    async fn env_request(
        &mut self,
        id: ChannelId,
        _name: &str,
        _value: &str,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }

    async fn pty_request(
        &mut self,
        id: ChannelId,
        _terminal: &str,
        _columns: u32,
        _rows: u32,
        _width: u32,
        _height: u32,
        _modes: &[(Pty, u32)],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }

    async fn shell_request(
        &mut self,
        id: ChannelId,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }

    async fn exec_request(
        &mut self,
        id: ChannelId,
        _command: &[u8],
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }

    async fn subsystem_request(
        &mut self,
        id: ChannelId,
        _name: &str,
        session: &mut server::Session,
    ) -> Result<(), Self::Error> {
        session.channel_success(id)
    }
}

async fn relay_session(
    local: Channel<server::Msg>,
    remote: Channel<client::Msg>,
    handle: server::Handle,
) {
    let channel = local.id();
    let (mut input, output) = local.split();
    let (mut source, destination) = remote.split();
    let incoming = async {
        while let Some(msg) = input.wait().await {
            match msg {
                ChannelMsg::Data { data } => destination.data_bytes(data).await?,
                ChannelMsg::ExtendedData { data, ext } => {
                    destination.extended_data_bytes(ext, data).await?
                }
                ChannelMsg::Eof => destination.eof().await?,
                ChannelMsg::Close => break,
                ChannelMsg::RequestPty {
                    term,
                    col_width,
                    row_height,
                    pix_width,
                    pix_height,
                    terminal_modes,
                    ..
                } => {
                    destination
                        .request_pty(
                            false,
                            &term,
                            col_width,
                            row_height,
                            pix_width,
                            pix_height,
                            &terminal_modes,
                        )
                        .await?;
                }
                ChannelMsg::SetEnv {
                    variable_name,
                    variable_value,
                    ..
                } => {
                    destination
                        .set_env(false, variable_name, variable_value)
                        .await?
                }
                ChannelMsg::WindowChange {
                    col_width,
                    row_height,
                    pix_width,
                    pix_height,
                } => {
                    destination
                        .window_change(col_width, row_height, pix_width, pix_height)
                        .await?
                }
                ChannelMsg::Signal { signal } => destination.signal(signal).await?,
                ChannelMsg::RequestShell { .. } => destination.request_shell(true).await?,
                ChannelMsg::Exec { command, .. } => destination.exec(true, command).await?,
                ChannelMsg::RequestSubsystem { name, .. } => {
                    destination.request_subsystem(true, name).await?
                }
                _ => {}
            }
        }
        Ok::<(), russh::Error>(())
    };
    let outgoing = async {
        while let Some(msg) = source.wait().await {
            match msg {
                ChannelMsg::Data { data } => output.data_bytes(data).await?,
                ChannelMsg::ExtendedData { data, ext } => {
                    output.extended_data_bytes(ext, data).await?
                }
                ChannelMsg::ExitStatus { exit_status } => output.exit_status(exit_status).await?,
                ChannelMsg::ExitSignal {
                    signal_name,
                    core_dumped,
                    error_message,
                    lang_tag,
                } => {
                    let _ = handle
                        .exit_signal_request(
                            channel,
                            signal_name,
                            core_dumped,
                            error_message,
                            lang_tag,
                        )
                        .await;
                }
                ChannelMsg::Eof => output.eof().await?,
                ChannelMsg::Failure => {
                    output
                        .extended_data(1, &b"The remote host refused the SSH request\n"[..])
                        .await?;
                    output.exit_status(1).await?;
                    break;
                }
                ChannelMsg::Close => break,
                _ => {}
            }
        }
        Ok::<(), russh::Error>(())
    };
    tokio::select! { _ = incoming => {}, _ = outgoing => {} }
    let _ = timeout(Duration::from_secs(1), async {
        let _ = tokio::join!(destination.close(), output.close());
    })
    .await;
}
