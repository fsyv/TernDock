mod abort;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use ring::digest::{Context, Digest, SHA256};
use russh::{Disconnect, client};
use serde_json::{Value, json};
use tauri::WebviewWindow;
use tauri::ipc::Channel as RendererChannel;
use tokio::{sync::watch, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{
    HostVerifier, KnownHost, SshConnection, SshOptions, TerminalEvent, Transport, agent, auth,
    diagnostics, message, metrics,
    port_forward::{self, RemoteRoutes},
    proxy, sftp, x11,
};

pub(super) fn fingerprint(proxy: Option<&proxy::Proxy>, jumps: &[Value]) -> Digest {
    let mut digest = Context::new(&SHA256);
    let proxy = proxy.filter(|proxy| proxy.usable());
    digest.update(&serde_json::to_vec(&proxy).expect("serializable SSH proxy"));
    for hop in jumps {
        let host = hop["hostname"]
            .as_str()
            .unwrap_or_default()
            .trim()
            .to_ascii_lowercase();
        let port = hop["port"].as_u64().filter(|port| *port > 0).unwrap_or(22);
        let user = hop["username"]
            .as_str()
            .filter(|user| !user.is_empty())
            .unwrap_or("root");
        let settings = [
            "hostId",
            "password",
            "privateKey",
            "certificate",
            "passphrase",
            "authMethod",
            "identityFilePaths",
            "identityAgent",
            "identitiesOnly",
            "agentPublicKeys",
            "useSshAgent",
            "verifyHostKeys",
            "requiresMfa",
            "totp",
            "proxy",
            "legacyAlgorithms",
            "skipEcdsaHostKey",
            "algorithmOverrides",
        ]
        .map(|key| &hop[key]);
        digest.update(
            &serde_json::to_vec(&(host, port, user, settings)).expect("serializable SSH hop"),
        );
    }
    digest.finish()
}

pub(super) struct HopProgress<'a> {
    output: &'a RendererChannel<TerminalEvent>,
    session_id: &'a str,
    index: usize,
    total: usize,
    label: String,
    address: String,
    enabled: bool,
    sftp: bool,
}

impl HopProgress<'_> {
    pub(super) fn emit(&self, status: &str, error: Option<&str>) {
        if self.sftp {
            let status = match status {
                "tcp-connected" | "forwarding" => return,
                "authenticated" => "connected",
                status => status,
            };
            let _ = self.output.send(TerminalEvent::SftpProgress { request: json!({
                "sessionId": self.session_id, "label": self.label, "status": status, "detail": error,
            })});
            return;
        }
        if self.enabled {
            let _ = self.output.send(TerminalEvent::ChainProgress {
                request: json!({
                    "sessionId": self.session_id,
                    "hop": self.index,
                    "total": self.total,
                    "label": self.label,
                    "status": status,
                    "error": error,
                    "address": self.address,
                }),
            });
        }
    }
}

fn hop_port(options: &SshOptions) -> u16 {
    options.port.filter(|port| *port != 0).unwrap_or(22)
}

pub(super) async fn authenticate(
    window: WebviewWindow,
    mut options: SshOptions,
    output: RendererChannel<TerminalEvent>,
    scope: &'static str,
) -> Result<Arc<Transport>, String> {
    let route = fingerprint(options.proxy.as_ref(), &options.jump_hosts);
    let endpoint = port_forward::endpoint_key(&options, &route).await;
    let known_hosts: Arc<[KnownHost]> = std::mem::take(&mut options.known_hosts).into();
    let jumps = std::mem::take(&mut options.jump_hosts);
    let mut hops = Vec::with_capacity(jumps.len() + 1);
    for value in jumps {
        let mut hop: SshOptions = serde_json::from_value(value).map_err(message)?;
        hop.session_id.clone_from(&options.session_id);
        hop.boot_epoch = options.boot_epoch;
        if hop.username.is_empty() {
            hop.username = "root".into();
        }
        hop.verify_host_keys = hop.verify_host_keys.or(options.verify_host_keys);
        hop.host_key_unattended = options.host_key_unattended;
        hop.keepalive_interval = hop.keepalive_interval.or(options.keepalive_interval);
        hop.keepalive_count_max = hop.keepalive_count_max.or(options.keepalive_count_max);
        hop.algorithms.legacy_algorithms = hop
            .algorithms
            .legacy_algorithms
            .or(options.algorithms.legacy_algorithms);
        hop.validate()?;
        hops.push(hop);
    }
    let total = hops.len() + 1;
    let first_proxy = hops
        .first()
        .and_then(|hop| hop.proxy.as_ref())
        .filter(|proxy| proxy.usable())
        .or(options.proxy.as_ref().filter(|proxy| proxy.usable()));
    let mut upstream = Vec::with_capacity(total - 1);
    let routes = if scope == "terminal" {
        agent::forwarding::requested(&options)
    } else {
        Vec::new()
    };
    let forwarding = Arc::new(agent::forwarding::Forwarder::new(routes));
    let no_forwarding = Arc::new(agent::forwarding::Forwarder::new(Vec::new()));
    let display = if scope == "terminal" { x11::Display::from_options(&options).await? } else { None };
    let ui = RouteUi {
        window: &window,
        output: &output,
        scope,
        known_hosts,
        display: display.as_ref(),
    };
    for (index, hop) in hops.iter().chain(std::iter::once(&options)).enumerate() {
        let target = index + 1 == total;
        let hostname = hop.hostname.trim();
        let port = hop_port(hop);
        let address = proxy::format_address(hostname, port);
        let label = if target && total > 1 {
            hop.extra
                .get("hostLabel")
                .or_else(|| hop.extra.get("label"))
        } else {
            hop.extra.get("label")
        }
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty())
        .unwrap_or(if target { hostname } else { &address })
        .to_owned();
        let progress = HopProgress {
            output: &output,
            session_id: &options.session_id,
            index: index + 1,
            total,
            label,
            address,
            enabled: total > 1 || scope == "test",
            sftp: scope == "sftp",
        };
        progress.emit("connecting", None);
        diagnostics::connection_event(&window, &options, "connecting");
        let previous = upstream.last();
        let forwarder = if target { &forwarding } else { &no_forwarding };
        let result = ui
            .connect(hop, &progress, previous, first_proxy, forwarder)
            .await;
        let connected = result.inspect_err(|error| {
            progress.emit("error", Some(error));
            diagnostics::connection_event(&window, &options, "connection error");
        })?;
        progress.emit(if target { "authenticated" } else { "connected" }, None);
        diagnostics::connection_event(&window, &options, "authenticated");
        if target {
            let remote_software = connected.software;
            let single_channel = hop
                .extra
                .get("singleChannelSsh")
                .and_then(Value::as_bool)
                .unwrap_or(false)
                || metrics::single_channel(&remote_software);
            return Ok(Arc::new(Transport {
                connection: connected.connection,
                _jump_connections: upstream,
                route,
                endpoint,
                remote_forwards: connected.remote_forwards,
                abort: connected.abort,
                disconnected: connected.disconnected,
                algorithms: hop.algorithms.clone(),
                hostname: hostname.into(),
                username: hop.username.clone(),
                port,
                #[cfg(windows)]
                host_id: hop.host_id.clone(),
                #[cfg(any(windows, target_os = "macos"))]
                agent_sftp_gb18030: Default::default(),
                file_protocol: sftp::FileProtocol::parse(
                    hop.extra.get("fileProtocol").and_then(Value::as_str),
                ),
                single_channel,
                metrics: metrics::State::default(),
                remote_software,
                ping_allowed: hop.keepalive_interval.is_some_and(|seconds| seconds > 0),
                forwarding,
                x11: display,
            }));
        }
        progress.emit("forwarding", None);
        upstream.push(connected.connection);
    }
    unreachable!("route always includes the destination");
}

struct RouteUi<'a> {
    window: &'a WebviewWindow,
    output: &'a RendererChannel<TerminalEvent>,
    scope: &'static str,
    known_hosts: Arc<[KnownHost]>,
    display: Option<&'a Arc<x11::Display>>,
}

struct Connected {
    connection: SshConnection,
    remote_forwards: Arc<RemoteRoutes>,
    abort: CancellationToken,
    disconnected: watch::Receiver<()>,
    software: String,
}

impl RouteUi<'_> {
    async fn connect(
        &self,
        options: &SshOptions,
        progress: &HopProgress<'_>,
        upstream: Option<&SshConnection>,
        proxy: Option<&proxy::Proxy>,
        forwarding: &Arc<agent::forwarding::Forwarder>,
    ) -> Result<Connected, String> {
        let host = options.hostname.trim();
        let port = hop_port(options);
        let tcp_timeout =
            Duration::from_millis(options.ssh_tcp_connect_timeout_ms.unwrap_or(15_000));
        let auth_timeout =
            Duration::from_millis(options.ssh_auth_ready_timeout_ms.unwrap_or(120_000));
        let accepted = Arc::new(Mutex::new(None));
        let config = Arc::new(client::Config {
            preferred: options.algorithms.preferred()?,
            keepalive_interval: options
                .keepalive_interval
                .filter(|seconds| *seconds > 0)
                .map(Duration::from_secs),
            keepalive_max: options.keepalive_count_max.unwrap_or(3),
            ..client::Config::default()
        });
        let mut keyboard_first = false;
        loop {
            let abort = CancellationToken::new();
            let cancel_failed_attempt = abort.clone().drop_guard();
            let remote_forwards = Arc::new(RemoteRoutes::default());
            let (lifetime, disconnected) = watch::channel(());
            let software = Arc::new(OnceLock::new());
            let stream = timeout(tcp_timeout, open_stream(upstream, proxy, host, port))
                .await
                .map_err(|_| format!("SSH connection to {} timed out", progress.address))??;
            progress.emit("tcp-connected", None);
            let banner = Arc::new(Mutex::new(String::new()));
            let (handshake, cancel) = watch::channel(());
            let handler = HostVerifier {
                window: self.window.clone(),
                output: self.output.clone(),
                session_id: options.session_id.clone(),
                epoch: options.boot_epoch,
                host: host.into(),
                port,
                verify: options.verify_host_keys.unwrap_or(true),
                unattended: options.host_key_unattended.unwrap_or(false),
                known_hosts: Arc::clone(&self.known_hosts),
                accepted: Arc::clone(&accepted),
                banner: Arc::clone(&banner),
                forwarding: Arc::clone(forwarding),
                handshake: cancel,
                remote_forwards: Arc::clone(&remote_forwards),
                x11: self.display.filter(|_| progress.index == progress.total).cloned(),
                _lifetime: lifetime,
            };
            let mut connection = timeout(
                auth_timeout,
                client::connect_stream(
                    Arc::clone(&config),
                    abort::Abortable::new(stream, &abort, Arc::clone(&software)),
                    handler,
                ),
            )
            .await
            .map_err(|_| "SSH handshake timed out")?
            .map_err(message)?;
            drop(handshake);
            progress.emit("authenticating", None);
            let ui = auth::AuthUi {
                window: self.window,
                output: self.output,
                options,
                scope: if matches!(self.scope, "test" | "sftp") {
                    "external"
                } else {
                    self.scope
                },
                banner: &banner,
                network_timeout: auth_timeout,
                progress,
                configured_credential_only: self.scope == "test"
                    && progress.index == progress.total,
            };
            let result = auth::negotiate(&mut connection, &ui, keyboard_first).await;
            if self.scope == "terminal"
                && let Err(error) = &result
                && error == "SSH authentication failed"
            {
                let _ = self.output.send(TerminalEvent::AuthFailed {
                    request: json!({"sessionId": options.session_id, "hostname": host, "error": error}),
                });
                diagnostics::connection_event(self.window, options, "authentication failed");
            }
            if matches!(result, Ok(auth::Outcome::Authenticated)) {
                cancel_failed_attempt.disarm();
                return Ok(Connected {
                    connection,
                    remote_forwards,
                    abort,
                    disconnected,
                    software: software.get().cloned().unwrap_or_default(),
                });
            }
            let _ = timeout(
                Duration::from_secs(1),
                connection.disconnect(Disconnect::ByApplication, "", "en"),
            )
            .await;
            result?;
            keyboard_first = true;
        }
    }
}

async fn open_stream(
    upstream: Option<&SshConnection>,
    proxy: Option<&proxy::Proxy>,
    host: &str,
    port: u16,
) -> Result<Box<dyn proxy::Stream>, String> {
    if let Some(upstream) = upstream {
        let channel = upstream
            .channel_open_direct_tcpip(proxy::unbracket(host), u32::from(port), "127.0.0.1", 0)
            .await
            .map_err(|err| {
                format!(
                    "SSH jump could not forward to {}: {err}",
                    proxy::format_address(host, port)
                )
            })?;
        Ok(Box::new(channel.into_stream()))
    } else if let Some(proxy) = proxy {
        proxy.connect(host, port).await
    } else {
        Ok(Box::new(proxy::direct(host, port).await?))
    }
}
