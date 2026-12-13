mod streams;
pub(in crate::ssh) use streams::outgoing;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, SystemTime};

use ring::digest::{Context, Digest, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, State, WebviewWindow, ipc::Channel};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{SshOptions, SshSessions, TerminalEvent, Transport, auth, authenticate, route};

pub(super) use streams::RemoteRoutes;
pub(super) type EndpointKey = [u8; 32];

#[cfg(windows)]
pub(super) async fn forward_to_editor(
    transport: Arc<Transport>,
    editor: russh::server::Handle,
    address: String,
    port: u16,
    stop: CancellationToken,
) -> Result<(u16, tokio::task::JoinHandle<()>), String> {
    let rule = ListenerOptions {
        kind: ForwardType::Remote, bind_address: address.clone(), local_port: port,
        target_host: String::new(), target_port: 0,
    };
    let bound = streams::bind(&transport, &rule, &stop).await?.ok_or("Forward cancelled")?;
    let port = bound.port;
    let task = tokio::spawn(bound.run_editor(transport, address, editor, stop));
    Ok((port, task))
}

pub(super) async fn endpoint_key(options: &SshOptions, route: &Digest) -> EndpointKey {
    let mut digest = Context::new(&SHA256);
    digest.update(route.as_ref());
    let endpoint = json!({
        "hostId": options.host_id,
        "hostname": options.hostname.trim().to_ascii_lowercase(),
        "port": options.port.filter(|port| *port != 0).unwrap_or(22),
        "username": options.username,
        "authMethod": options.auth_method.as_deref().unwrap_or("auto"),
        "authPolicyVersion": options.extra.get("authPolicyVersion"),
        "password": options.password,
        "totp": options.totp,
        "privateKey": options.private_key,
        "certificate": options.certificate,
        "requiresMfa": options.requires_mfa.unwrap_or(false),
        "passphrase": options.passphrase,
        "publicKey": options.extra.get("publicKey"),
        "keyId": options.extra.get("keyId"),
        "useSshAgent": options.use_ssh_agent,
        "agentPublicKeys": options.agent_public_keys,
        "identityAgent": options.identity_agent,
        "identitiesOnly": options.identities_only.unwrap_or(false),
        "keepaliveInterval": options.keepalive_interval.unwrap_or(0),
        "keepaliveCountMax": options.keepalive_count_max.unwrap_or(3),
        "algorithms": options.algorithms,
        "verifyHostKeys": options.verify_host_keys.unwrap_or(true),
        "hostKeyUnattended": options.host_key_unattended.unwrap_or(false),
    });
    digest.update(&serde_json::to_vec(&endpoint).expect("serializable SSH endpoint"));
    let mut trusted = Vec::new();
    let target_verifies = options.verify_host_keys.unwrap_or(true);
    for host in &options.known_hosts {
        let target = target_verifies
            && host.corresponds_to(options.hostname.trim(), options.port.unwrap_or(22));
        let jump = options.jump_hosts.iter().any(|hop| {
            hop["verifyHostKeys"].as_bool().unwrap_or(target_verifies)
                && hop["hostname"].as_str().is_some_and(|name| {
                    let port = hop["port"]
                        .as_u64()
                        .and_then(|port| u16::try_from(port).ok())
                        .unwrap_or(22);
                    host.corresponds_to(name.trim(), port)
                })
        });
        if target || jump {
            trusted.push((&host.hostname, host.port, host.fingerprint()));
        }
    }
    trusted.sort_unstable();
    digest.update(&serde_json::to_vec(&trusted).expect("serializable known hosts"));
    let jump_keys = options.jump_hosts.iter().flat_map(|hop| {
        hop["identityFilePaths"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
    });
    for path in options
        .identity_file_paths
        .iter()
        .map(String::as_str)
        .chain(jump_keys)
    {
        let content = auth::keys::read_key_file(&crate::shell::expand_home(path))
            .await
            .ok();
        digest.update(&serde_json::to_vec(&(path, content)).expect("serializable identity file"));
    }
    digest.finish().as_ref().try_into().expect("SHA-256 digest")
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum ForwardType {
    Local,
    Remote,
    Dynamic,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StartOptions {
    rule_id: Option<String>,
    tunnel_id: String,
    #[serde(rename = "type")]
    kind: ForwardType,
    local_port: u16,
    bind_address: Option<String>,
    remote_host: Option<String>,
    remote_port: Option<u16>,
    reuse_transport: Option<bool>,
    #[serde(flatten)]
    ssh: SshOptions,
}

impl StartOptions {
    pub(super) fn desktop(tunnel_id: String, ssh: SshOptions, target: String, port: u16) -> Self {
        Self {
            rule_id: None,
            tunnel_id,
            kind: ForwardType::Local,
            local_port: 0,
            bind_address: Some("127.0.0.1".into()),
            remote_host: Some(target),
            remote_port: Some(port),
            reuse_transport: Some(true),
            ssh,
        }
    }
}

#[derive(Clone)]
struct ListenerOptions {
    kind: ForwardType,
    bind_address: String,
    local_port: u16,
    target_host: String,
    target_port: u16,
}

impl ListenerOptions {
    fn from_start(options: &StartOptions) -> Result<Self, String> {
        let bind = options
            .bind_address
            .as_deref()
            .unwrap_or("127.0.0.1")
            .trim();
        let target_host = options.remote_host.as_deref().unwrap_or("127.0.0.1").trim();
        let target_port = options.remote_port.unwrap_or(0);
        if bind.chars().any(char::is_control) || target_host.chars().any(char::is_control) {
            return Err("Invalid forwarding address".into());
        }
        if options.kind != ForwardType::Dynamic && target_port == 0 {
            return Err("Missing port forwarding destination port".into());
        }
        let bind_address = match (options.kind, bind) {
            (ForwardType::Remote, value) => value,
            (_, "*") => "0.0.0.0",
            (_, "") => "127.0.0.1",
            (_, value) => value,
        };
        Ok(Self {
            kind: options.kind,
            bind_address: bind_address.into(),
            local_port: options.local_port,
            target_host: if target_host.is_empty() {
                "127.0.0.1".into()
            } else {
                target_host.into()
            },
            target_port,
        })
    }
}

#[derive(Clone, Copy, Eq, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Phase {
    Connecting,
    Active,
    Stopping,
    Inactive,
    Error,
}

struct Tunnel {
    kind: ForwardType,
    rule_id: Option<String>,
    phase: Phase,
    error: Option<String>,
    bound_port: Option<u16>,
    updated_at: u64,
    stop: CancellationToken,
    done: watch::Sender<bool>,
    transport: Option<Weak<Transport>>,
}

impl Tunnel {
    fn status(&self, id: &str) -> Value {
        let status = if self.phase == Phase::Stopping {
            if self.bound_port.is_some() {
                Phase::Active
            } else {
                Phase::Connecting
            }
        } else {
            self.phase
        };
        json!({ "tunnelId": id, "ruleId": self.rule_id, "type": self.kind, "status": status, "error": self.error })
    }

    fn record(&self, id: &str, revision: u64) -> Value {
        json!({
            "tunnelId": id, "ruleId": self.rule_id, "phase": self.phase, "error": self.error,
            "revision": revision, "updatedAt": self.updated_at, "cleanupRequired": false,
        })
    }
}

struct Runtime {
    epoch: String,
    revision: u64,
    tunnels: HashMap<String, Tunnel>,
    watchers: HashMap<String, Channel<Value>>,
    dials: HashMap<EndpointKey, Weak<AsyncMutex<()>>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            epoch: Uuid::new_v4().to_string(),
            revision: 0,
            tunnels: HashMap::new(),
            watchers: HashMap::new(),
            dials: HashMap::new(),
        }
    }
}

impl Runtime {
    fn publish(&mut self, mut update: Value) {
        self.revision += 1;
        update["epoch"] = json!(self.epoch);
        update["revision"] = json!(self.revision);
        self.watchers
            .retain(|_, watcher| watcher.send(update.clone()).is_ok());
    }

    fn phase(&mut self, id: &str, phase: Phase, error: Option<String>) {
        let tunnel = self.tunnels.get_mut(id).expect("registered port forward");
        tunnel.phase = phase;
        tunnel.error = error;
        tunnel.updated_at = u64::try_from(
            SystemTime::UNIX_EPOCH
                .elapsed()
                .unwrap_or_default()
                .as_millis(),
        )
        .unwrap_or(u64::MAX);
        let record = tunnel.record(id, self.revision + 1);
        self.publish(json!({ "kind": "upsert", "record": record }));
    }

    fn snapshot(&self) -> Value {
        let records: Vec<_> = self
            .tunnels
            .iter()
            .map(|(id, value)| value.record(id, self.revision))
            .collect();
        json!({ "epoch": self.epoch, "revision": self.revision, "records": records })
    }

    fn dial_lock(&mut self, endpoint: EndpointKey) -> Arc<AsyncMutex<()>> {
        self.dials.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = self.dials.get(&endpoint).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        self.dials.insert(endpoint, Arc::downgrade(&lock));
        lock
    }

    fn stop(&mut self, id: &str) -> Option<watch::Receiver<bool>> {
        let tunnel = self.tunnels.get(id)?;
        let done = tunnel.done.subscribe();
        if tunnel.phase != Phase::Stopping {
            tunnel.stop.cancel();
            self.phase(id, Phase::Stopping, None);
        }
        Some(done)
    }
}

#[derive(Default)]
pub struct PortForwards(Mutex<Runtime>);

impl PortForwards {
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn external_tunnels(&self) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .tunnels
            .iter()
            .filter(|(_, tunnel)| tunnel.rule_id.is_some())
            .map(|(id, tunnel)| tunnel.status(id))
            .collect()
    }

    pub(super) fn reusable(&self, endpoint: &EndpointKey) -> Option<Arc<Transport>> {
        self.0
            .lock()
            .unwrap()
            .tunnels
            .values()
            .filter(|tunnel| matches!(tunnel.phase, Phase::Active | Phase::Connecting))
            .filter_map(|tunnel| tunnel.transport.as_ref().and_then(Weak::upgrade))
            .find(|transport| {
                transport.endpoint == *endpoint
                    && !transport.single_channel
                    && !transport.connection.is_closed()
                    && !transport.abort.is_cancelled()
            })
    }

    pub fn remove_window(&self, label: &str) {
        self.0.lock().unwrap().watchers.remove(label);
    }

    pub fn close_all(&self) {
        let mut runtime = self.0.lock().unwrap();
        let ids: Vec<_> = runtime.tunnels.keys().cloned().collect();
        for id in ids {
            runtime.stop(&id);
        }
    }
}

fn failure(id: &str, error: &str) -> Value {
    json!({ "tunnelId": id, "success": false, "error": error })
}

fn cancelled(id: &str) -> Value {
    json!({ "tunnelId": id, "success": false, "cancelled": true })
}

#[tauri::command]
pub async fn start_port_forward(
    window: WebviewWindow,
    mut options: StartOptions,
    output: Channel<TerminalEvent>,
) -> Value {
    let id = options.tunnel_id.clone();
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return failure(&id, &error);
    }
    options.ssh.session_id.clone_from(&id);
    if options.ssh.username.trim().is_empty() {
        options.ssh.username = "root".into();
    }
    if let Err(error) = options.ssh.validate() {
        return failure(&id, &error);
    }
    let rule = match ListenerOptions::from_start(&options) {
        Ok(rule) => rule,
        Err(error) => return failure(&id, &error),
    };
    let stop = CancellationToken::new();
    {
        let state = window.state::<PortForwards>();
        let mut runtime = state.0.lock().unwrap();
        if let Some((existing_id, existing)) =
            runtime.tunnels.iter().find(|(existing_id, tunnel)| {
                **existing_id == id
                    || options
                        .rule_id
                        .as_ref()
                        .is_some_and(|rule_id| tunnel.rule_id.as_ref() == Some(rule_id))
            })
        {
            if existing.phase == Phase::Stopping {
                return failure(existing_id, "The port forwarding tunnel is still stopping");
            }
            return json!({
                "tunnelId": existing_id, "success": true, "reused": true,
                "status": existing.phase, "localPort": existing.bound_port,
            });
        }
        runtime.tunnels.insert(
            id.clone(),
            Tunnel {
                kind: rule.kind,
                rule_id: options.rule_id,
                phase: Phase::Connecting,
                error: None,
                bound_port: None,
                updated_at: 0,
                stop: stop.clone(),
                done: watch::channel(false).0,
                transport: None,
            },
        );
        runtime.phase(&id, Phase::Connecting, None);
    }
    let attempt = Attempt {
        window,
        id: id.clone(),
        stop,
    };
    let reuse = options.reuse_transport.unwrap_or(true)
        && options
            .ssh
            .extra
            .get("singleChannelSsh")
            .and_then(Value::as_bool)
            != Some(true);
    let (ready, result) = tokio::sync::oneshot::channel();
    tauri::async_runtime::spawn(attempt.run(options.ssh, output, rule, reuse, ready));
    result
        .await
        .unwrap_or_else(|_| failure(&id, "Port forwarding task ended before starting"))
}

struct Attempt {
    window: WebviewWindow,
    id: String,
    stop: CancellationToken,
}

impl Attempt {
    async fn authenticate(
        &self,
        options: SshOptions,
        output: Channel<TerminalEvent>,
        reuse: bool,
    ) -> Result<Arc<Transport>, String> {
        if !reuse {
            return authenticate(self.window.clone(), options, output, "external").await;
        }
        let endpoint = endpoint_key(
            &options,
            &route::fingerprint(options.proxy.as_ref(), &options.jump_hosts),
        )
        .await;
        let state = self.window.state::<PortForwards>();
        let lock = state.0.lock().unwrap().dial_lock(endpoint);
        let _dial = lock.lock().await;
        let reusable = |connection: &Arc<Transport>| {
            connection.endpoint == endpoint
                && !connection.single_channel
                && !connection.connection.is_closed()
                && !connection.abort.is_cancelled()
        };
        let live_terminal = self
            .window
            .state::<SshSessions>()
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|session| !*session.stop.borrow())
            .filter_map(|session| session.transport.get().cloned())
            .find(reusable);
        let live_forward = || {
            state
                .0
                .lock()
                .unwrap()
                .tunnels
                .values()
                .filter(|tunnel| matches!(tunnel.phase, Phase::Active | Phase::Connecting))
                .filter_map(|tunnel| tunnel.transport.as_ref().and_then(Weak::upgrade))
                .find(reusable)
        };
        let transport = match live_terminal.or_else(live_forward) {
            Some(transport) => transport,
            None => authenticate(self.window.clone(), options, output, "external").await?,
        };
        if let Some(tunnel) = state.0.lock().unwrap().tunnels.get_mut(&self.id) {
            tunnel.transport = Some(Arc::downgrade(&transport));
        }
        Ok(transport)
    }

    async fn run(
        self,
        options: SshOptions,
        output: Channel<TerminalEvent>,
        rule: ListenerOptions,
        reuse: bool,
        ready: tokio::sync::oneshot::Sender<Value>,
    ) {
        let start = async {
            let transport = tokio::select! {
                biased;
                _ = self.stop.cancelled() => return Ok(None),
                result = self.authenticate(options, output, reuse) => result?,
            };
            let bound = streams::bind(&transport, &rule, &self.stop).await?;
            Ok::<_, String>(bound.map(|bound| (transport, bound)))
        }
        .await;

        if self.stop.is_cancelled() {
            self.window
                .state::<SshSessions>()
                .cancel_host_keys(self.window.label(), &self.id);
        }

        let error = match start {
            Ok(Some((transport, bound))) => {
                let port = bound.port;
                {
                    let state = self.window.state::<PortForwards>();
                    let mut runtime = state.0.lock().unwrap();
                    if self.stop.is_cancelled() {
                        let _ = ready.send(cancelled(&self.id));
                    } else {
                        runtime.tunnels.get_mut(&self.id).unwrap().bound_port = Some(port);
                        runtime.phase(&self.id, Phase::Active, None);
                        let _ = ready.send(
                            json!({ "tunnelId": self.id, "success": true, "localPort": port }),
                        );
                    }
                }
                bound.run(transport, rule, self.stop.clone()).await.err()
            }
            Ok(None) => {
                let _ = ready.send(cancelled(&self.id));
                None
            }
            Err(error) => {
                if self.stop.is_cancelled() {
                    let _ = ready.send(cancelled(&self.id));
                    None
                } else {
                    let _ = ready.send(failure(&self.id, &error));
                    Some(error)
                }
            }
        };
        let state = self.window.state::<PortForwards>();
        let mut runtime = state.0.lock().unwrap();
        let phase = if error.is_some() {
            Phase::Error
        } else {
            Phase::Inactive
        };
        runtime.phase(&self.id, phase, error);
        if let Some(tunnel) = runtime.tunnels.remove(&self.id) {
            if phase == Phase::Inactive {
                runtime.publish(
                    json!({ "kind": "remove", "tunnelId": self.id, "ruleId": tunnel.rule_id }),
                );
            }
            tunnel.done.send_replace(true);
        }
    }
}

#[tauri::command]
pub fn watch_port_forwards(window: WebviewWindow, output: Channel<Value>) -> Value {
    let state = window.state::<PortForwards>();
    let mut runtime = state.0.lock().unwrap();
    runtime.watchers.insert(window.label().into(), output);
    runtime.snapshot()
}

#[tauri::command]
pub fn port_forward_snapshot(state: State<'_, PortForwards>) -> Value {
    state.0.lock().unwrap().snapshot()
}

#[tauri::command]
pub fn list_port_forwards(state: State<'_, PortForwards>) -> Vec<Value> {
    state
        .0
        .lock()
        .unwrap()
        .tunnels
        .iter()
        .map(|(id, tunnel)| tunnel.status(id))
        .collect()
}

#[tauri::command]
pub fn port_forward_status(state: State<'_, PortForwards>, tunnel_id: &str) -> Value {
    state.0.lock().unwrap().tunnels.get(tunnel_id).map_or_else(
        || json!({ "tunnelId": tunnel_id, "status": "inactive" }),
        |tunnel| tunnel.status(tunnel_id),
    )
}

async fn wait_stopped(mut done: watch::Receiver<bool>) -> Result<(), &'static str> {
    timeout(Duration::from_secs(9), done.wait_for(|done| *done))
        .await
        .map_err(|_| "Timed out stopping port forwarding")?
        .map_err(|_| "Port forwarding task stopped unexpectedly")?;
    Ok(())
}

#[tauri::command]
pub async fn stop_port_forward(window: WebviewWindow, tunnel_id: String) -> Value {
    let state = window.state::<PortForwards>();
    let done = state.0.lock().unwrap().stop(&tunnel_id);
    let Some(done) = done else {
        return failure(&tunnel_id, "Tunnel not found");
    };
    match wait_stopped(done).await {
        Ok(()) => json!({ "tunnelId": tunnel_id, "success": true }),
        Err(error) => failure(&tunnel_id, error),
    }
}

#[tauri::command]
pub async fn stop_port_forwards(window: WebviewWindow, rule_id: Option<String>) -> Value {
    let state = window.state::<PortForwards>();
    let stops = {
        let mut runtime = state.0.lock().unwrap();
        let ids: Vec<_> = runtime
            .tunnels
            .iter()
            .filter(|(_, tunnel)| rule_id.is_none() || rule_id == tunnel.rule_id)
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| runtime.stop(id))
            .collect::<Vec<_>>()
    };
    let mut stopped = 0;
    let mut errors = Vec::new();
    for done in stops {
        match wait_stopped(done).await {
            Ok(()) => stopped += 1,
            Err(error) => errors.push(error),
        }
    }
    json!({ "stopped": stopped, "failed": errors.len(), "errors": errors })
}
