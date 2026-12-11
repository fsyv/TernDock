mod endpoint;
mod relay;
mod tls;
mod via_host;

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use tokio::{
    net::TcpStream,
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use self::endpoint::Endpoint;
use super::{
    GuestError, InstalledPlugin, Plugins, array, field,
    permissions::declarations,
    runtime::Peer,
    streams::{Reader, Streams, Writer},
};
use crate::ssh::desktop::{PluginTunnel, Stream};

const FEATURE: &str = "network.byte-streams";
const HOST_FEATURE: &str = "network.host-byte-streams";
const DIRECT_PERMISSION: &str = "network.stream";
pub(super) const HOST_PERMISSION: &str = "network.hostStream";
const WINDOW: usize = 65_536;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const IDLE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const LIFETIME: Duration = Duration::from_secs(8 * 60 * 60);

type Reply = oneshot::Sender<Result<Value, GuestError>>;

enum Command {
    Attach(Reply),
    Upgrade(Value, Reply),
}

type Transport = Box<dyn Stream>;

enum Socket {
    Plain(Transport),
    Tls(Box<tokio_rustls::client::TlsStream<Transport>>),
}

struct ReadyStream {
    socket: Socket,
    hosted: Option<via_host::ReadyHost>,
}

#[derive(Clone)]
struct Owner {
    plugin: String,
    runtime: String,
}

impl Owner {
    fn matches(&self, plugin: Option<&str>, runtime: Option<&str>) -> bool {
        plugin.is_none_or(|id| id == self.plugin) && runtime.is_none_or(|id| id == self.runtime)
    }
}

struct Record {
    owner: Owner,
    stop: CancellationToken,
    commands: mpsc::Sender<Command>,
    binding: Option<String>,
}

#[derive(Default)]
struct Records {
    open: HashMap<Uuid, Record>,
    closed: VecDeque<(Uuid, Owner)>,
}

#[derive(Default)]
pub(super) struct ByteStreams(Arc<Mutex<Records>>);

struct Reservation {
    records: Arc<Mutex<Records>>,
    id: Uuid,
    stop: CancellationToken,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.stop.cancel();
        let mut records = self.records.lock().unwrap();
        if let Some(record) = records.open.remove(&self.id) {
            records.closed.push_back((self.id, record.owner));
            if records.closed.len() > 256 {
                records.closed.pop_front();
            }
        }
    }
}

impl Reservation {
    fn bind(&self, token: &str) -> Result<(), GuestError> {
        let mut records = self.records.lock().unwrap();
        let record = records
            .open
            .get_mut(&self.id)
            .filter(|entry| !entry.stop.is_cancelled())
            .ok_or_else(denied)?;
        record.binding = Some(token.into());
        Ok(())
    }
}

impl ByteStreams {
    fn reserve(
        &self,
        plugin: &str,
        runtime: &str,
    ) -> Result<(Reservation, mpsc::Receiver<Command>), GuestError> {
        let mut records = self.0.lock().unwrap();
        if records.open.len() >= 128
            || records
                .open
                .values()
                .filter(|entry| entry.owner.runtime == runtime)
                .count()
                >= 24
        {
            return Err(failure(-32008, "Byte stream connection limit exceeded"));
        }
        let id = Uuid::new_v4();
        let stop = CancellationToken::new();
        let (commands, receiver) = mpsc::channel(4);
        records.open.insert(
            id,
            Record {
                owner: Owner {
                    plugin: plugin.into(),
                    runtime: runtime.into(),
                },
                stop: stop.clone(),
                commands,
                binding: None,
            },
        );
        Ok((
            Reservation {
                records: self.0.clone(),
                id,
                stop,
            },
            receiver,
        ))
    }

    pub(super) fn release(&self, plugin: Option<&str>, runtime: Option<&str>) {
        let mut records = self.0.lock().unwrap();
        for entry in records
            .open
            .values()
            .filter(|entry| entry.owner.matches(plugin, runtime))
        {
            entry.stop.cancel();
        }
        records
            .closed
            .retain(|(_, owner)| !owner.matches(plugin, runtime));
    }

    pub(super) fn release_binding(&self, plugin: &str, token: &str) {
        let records = self.0.lock().unwrap();
        for entry in records
            .open
            .values()
            .filter(|entry| entry.owner.plugin == plugin && entry.binding.as_deref() == Some(token))
        {
            entry.stop.cancel();
        }
    }

    fn request(
        &self,
        id: Uuid,
        plugin: &str,
        runtime: &str,
        close: bool,
    ) -> Result<Option<mpsc::Sender<Command>>, GuestError> {
        let records = self.0.lock().unwrap();
        if let Some(record) = records
            .open
            .get(&id)
            .filter(|entry| entry.owner.matches(Some(plugin), Some(runtime)))
        {
            return if close {
                record.stop.cancel();
                Ok(None)
            } else if record.stop.is_cancelled() {
                Err(denied())
            } else {
                Ok(Some(record.commands.clone()))
            };
        }
        if close
            && records.closed.iter().any(|(closed_id, owner)| {
                *closed_id == id && owner.matches(Some(plugin), Some(runtime))
            })
        {
            Ok(None)
        } else {
            Err(denied())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handles_remain_runtime_bound_until_retired() {
        let streams = ByteStreams::default();
        let (handle, _) = streams.reserve("plugin", "runtime").ok().unwrap();
        let id = handle.id;
        assert!(
            streams
                .request(id, "plugin", "another-runtime", false)
                .is_err()
        );
        assert!(
            streams
                .request(id, "another-plugin", "runtime", true)
                .is_err()
        );
        assert!(
            streams
                .request(id, "plugin", "runtime", true)
                .ok()
                .unwrap()
                .is_none()
        );
        assert!(handle.stop.is_cancelled());
        drop(handle);
        assert!(streams.request(id, "plugin", "runtime", true).is_ok());
        assert!(
            streams
                .request(id, "plugin", "another-runtime", true)
                .is_err()
        );
    }

    #[test]
    fn revoking_a_saved_tunnel_only_releases_connections_for_that_binding() {
        let streams = ByteStreams::default();
        let (first, _) = streams.reserve("plugin", "runtime").ok().unwrap();
        let (other_binding, _) = streams.reserve("plugin", "runtime").ok().unwrap();
        let (other_plugin, _) = streams.reserve("another", "another").ok().unwrap();
        assert!(first.bind("first").is_ok());
        assert!(other_binding.bind("second").is_ok());
        assert!(other_plugin.bind("first").is_ok());
        streams.release_binding("plugin", "first");
        assert!(first.stop.is_cancelled());
        assert!(!other_binding.stop.is_cancelled());
        assert!(!other_plugin.stop.is_cancelled());
    }
}

impl Plugins {
    pub(super) async fn byte_stream_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        peer: &Arc<Peer>,
        method: &str,
        params: &Value,
    ) -> Result<Value, GuestError> {
        if !array(&plugin.manifest["features"]["required"])
            .iter()
            .any(|feature| feature == FEATURE)
        {
            return Err(failure(-32012, "Byte stream feature was not negotiated"));
        }
        let schema = contract()?;
        let validator = match method {
            "network.stream.connect" => &schema.connect,
            "network.stream.connectViaHost" => {
                if !array(&plugin.manifest["features"]["required"])
                    .iter()
                    .any(|feature| feature == HOST_FEATURE)
                {
                    return Err(failure(
                        -32012,
                        "Host byte stream feature was not negotiated",
                    ));
                }
                &schema.host_connect
            }
            "network.stream.upgradeTls" => &schema.upgrade,
            _ => &schema.handle,
        };
        validator
            .validate(params)
            .map_err(|_| failure(-32003, "Byte stream parameters violate the contract"))?;
        if method == "network.stream.connect" {
            return self
                .connect_byte_stream(app, plugin, peer, params, false)
                .await;
        }
        if method == "network.stream.connectViaHost" {
            return self
                .connect_byte_stream(app, plugin, peer, params, true)
                .await;
        }
        let id = Uuid::parse_str(field(params, "handleId")?)
            .map_err(|_| failure(-32003, "Byte stream handle is invalid"))?;
        let Some(commands) = self.byte_streams.request(
            id,
            &plugin.id,
            peer.label(),
            method == "network.stream.close",
        )?
        else {
            return Ok(Value::Null);
        };
        let (reply, result) = oneshot::channel();
        let command = if method == "network.stream.attach" {
            Command::Attach(reply)
        } else {
            Command::Upgrade(params.clone(), reply)
        };
        commands
            .try_send(command)
            .map_err(|_| failure(-32009, "Byte stream command could not be queued"))?;
        result
            .await
            .map_err(|_| failure(-32014, "Byte stream closed"))?
    }

    async fn connect_byte_stream(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        peer: &Arc<Peer>,
        params: &Value,
        hosted: bool,
    ) -> Result<Value, GuestError> {
        let endpoint = Endpoint::parse(field(params, "endpoint")?)
            .map_err(|message| failure(-32003, message))?;
        let revision = self.permissions.revision(plugin);
        let (reservation, commands) = self.byte_streams.reserve(&plugin.id, peer.label())?;
        let setup = async {
            if hosted {
                let request = via_host::Request {
                    app,
                    plugin,
                    runtime: peer.label(),
                    revision: &revision,
                };
                return via_host::connect(self, request, params, &endpoint, &reservation).await;
            }
            let local = self
                .authorize_byte_endpoint(
                    app,
                    plugin,
                    peer.label(),
                    &endpoint,
                    params["allowLocal"] == true,
                    &revision,
                )
                .await?;
            self.assert_extension(app, plugin, &revision)?;
            let socket: Transport = Box::new(
                timeout(CONNECT_TIMEOUT, async {
                    let addr = endpoint
                        .resolve(local)
                        .await
                        .map_err(|message| failure(-32007, message))?;
                    TcpStream::connect(addr)
                        .await
                        .map_err(|_| failure(-32014, "Byte stream transport connection failed"))
                })
                .await
                .map_err(|_| failure(-32004, "Byte stream connection timed out"))??,
            );
            let socket = if endpoint.tls {
                let tls = tls::connect(socket, &endpoint, params)
                    .await
                    .map_err(|message| failure(-32007, message))?;
                self.verify_byte_certificate(
                    app,
                    plugin,
                    peer.label(),
                    tls.review.as_ref(),
                    &revision,
                    DIRECT_PERMISSION,
                )
                .await?;
                Socket::Tls(Box::new(tls.socket))
            } else {
                Socket::Plain(socket)
            };
            Ok(Some(ReadyStream {
                socket,
                hosted: None,
            }))
        };
        let ready = tokio::select! {
            biased;
            _ = reservation.stop.cancelled() => return Err(failure(-32001, "Byte stream connection cancelled")),
            result = setup => result?,
        };
        let Some(ReadyStream { socket, hosted }) = ready else {
            return Ok(json!({"cancelled":true}));
        };
        self.assert_extension(app, plugin, &revision)?;
        if reservation.stop.is_cancelled() {
            return Err(failure(-32001, "Byte stream connection cancelled"));
        }
        let input_id = format!("byte-in-{}", Uuid::new_v4());
        let output_id = format!("byte-out-{}", Uuid::new_v4());
        let input = Streams::expect_window(peer, input_id.clone(), Some(WINDOW))?;
        let mut descriptor = json!({"handleId":reservation.id,"endpoint":endpoint.name,
            "inputStreamId":input_id,"outputStreamId":output_id,"windowBytes":WINDOW});
        let permission = if hosted.is_some() {
            HOST_PERMISSION
        } else {
            DIRECT_PERMISSION
        };
        let (tunnel, completed) = if let Some(hosted) = hosted {
            if let Some(token) = hosted.binding {
                descriptor["hostBindingToken"] = json!(token);
            }
            (Some(hosted.tunnel), Some(hosted.completed))
        } else {
            (None, None)
        };
        let connection = Connection {
            app: app.clone(),
            plugin: plugin.clone(),
            peer: peer.clone(),
            endpoint,
            revision,
            reservation,
            commands,
            input,
            output_id,
            permission,
            _tunnel: tunnel,
        };
        self.permissions
            .audit(&plugin.id, "network.stream.open", permission, "allow");
        tauri::async_runtime::spawn(connection.run(socket));
        if let Some(completed) = completed {
            let _ = completed.send(());
        }
        Ok(descriptor)
    }

    async fn authorize_byte_endpoint(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        endpoint: &Endpoint,
        allow_local: bool,
        revision: &str,
    ) -> Result<bool, GuestError> {
        if !has_stream_permission(plugin)
            || self
                .read_values(&self.file(plugin, "permissions"))?
                .get("network.stream")
                == Some(&json!("deny"))
        {
            return Err(denied());
        }
        if !allow_local && exact_declaration(plugin, &endpoint.name) {
            self.authorize_resource(
                app,
                "main",
                plugin,
                ("network.stream", &endpoint.name),
                "Open byte stream to the declared endpoint",
                None,
            )
            .await
            .map_err(|message| failure(-32007, message))?;
            return Ok(false);
        }
        let local = allow_local || endpoint.local_literal();
        let grant = format!("endpoint:{local}:{}", endpoint.name);
        if !self.has_byte_stream_grant(plugin, &grant)? {
            let request = json!({"kind":"network.stream.confirm", "endpoint":endpoint.name,
                "host":endpoint.host, "port":endpoint.port, "transport":if endpoint.tls { "tls" } else { "tcp" }, "isLocal":local});
            let result = self.interact(app, plugin, runtime, &request).await?;
            if result["approved"] != true {
                return Err(failure(-32001, "Byte stream connection cancelled"));
            }
            if result["remember"] == true {
                self.remember_byte_stream_grant(app, plugin, revision, grant)?;
            }
        }
        Ok(local)
    }

    async fn verify_byte_certificate(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        review: Option<&Value>,
        revision: &str,
        permission: &str,
    ) -> Result<(), GuestError> {
        let Some(request) = review else {
            return Ok(());
        };
        let grant = format!(
            "certificate:{}:{}",
            field(request, "endpoint")?,
            field(request, "fingerprint256")?
        );
        if !self.has_byte_stream_grant(plugin, &grant)? {
            let result = self
                .interact_with_stream_permission(app, plugin, runtime, request, permission)
                .await?;
            if result["approved"] != true {
                return Err(failure(-32007, "TLS certificate was rejected by user"));
            }
            if result["remember"] == true {
                self.remember_byte_stream_grant(app, plugin, revision, grant)?;
            }
        }
        Ok(())
    }

    pub(super) fn byte_stream_grants_path(&self, plugin: &str, source: &str) -> PathBuf {
        let fingerprint = ring::digest::digest(&ring::digest::SHA256, source.as_bytes());
        let key: String = fingerprint
            .as_ref()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        self.data
            .join(format!("{plugin}-byte-stream-grants-{key}.json"))
    }

    fn has_byte_stream_grant(&self, plugin: &InstalledPlugin, key: &str) -> Result<bool, String> {
        Ok(self
            .read_values(&self.byte_stream_grants_path(&plugin.id, &plugin.source.id))?
            .contains_key(key))
    }

    fn remember_byte_stream_grant(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        revision: &str,
        key: String,
    ) -> Result<(), String> {
        self.assert_extension(app, plugin, revision)?;
        let _io = self.io.lock().unwrap();
        if self.permissions.revision(plugin) != revision {
            return Err("Plugin authorization changed during the request".into());
        }
        let path = self.byte_stream_grants_path(&plugin.id, &plugin.source.id);
        let mut grants = self.read_values(&path)?;
        grants.insert(key, json!(chrono::Utc::now().timestamp_millis()));
        if grants.len() > 256
            && let Some(oldest) = grants
                .iter()
                .min_by_key(|(_, date)| date.as_i64())
                .map(|(key, _)| key.clone())
        {
            grants.remove(&oldest);
        }
        self.write_values(&path, &grants)
    }

    pub(super) fn clear_byte_stream_grants(&self, plugin: &InstalledPlugin) -> Result<(), String> {
        let _io = self.io.lock().unwrap();
        match std::fs::remove_file(self.byte_stream_grants_path(&plugin.id, &plugin.source.id)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.to_string()),
        }
    }
}

struct Connection {
    app: AppHandle,
    plugin: InstalledPlugin,
    peer: Arc<Peer>,
    endpoint: Endpoint,
    revision: String,
    reservation: Reservation,
    commands: mpsc::Receiver<Command>,
    input: Reader,
    output_id: String,
    permission: &'static str,
    _tunnel: Option<PluginTunnel>,
}

impl Connection {
    async fn run(mut self, socket: Socket) {
        let stop = self.reservation.stop.clone();
        tokio::select! {
            biased;
            _ = stop.cancelled() => {},
            _ = timeout(LIFETIME, self.serve(socket)) => {},
        }
        self.app.state::<Plugins>().permissions.audit(
            &self.plugin.id,
            "network.stream.close",
            self.permission,
            "allow",
        );
    }

    async fn serve(&mut self, mut socket: Socket) -> Result<(), GuestError> {
        let output = loop {
            match timeout(IDLE_TIMEOUT, self.commands.recv()).await {
                Ok(Some(Command::Attach(reply))) => {
                    let opened = timeout(CONNECT_TIMEOUT, self.input.opened())
                        .await
                        .map_err(|_| failure(-32004, "Byte stream input was not opened"))?;
                    opened?;
                    let output = Streams::open_window(&self.peer, self.output_id.clone(), WINDOW)?;
                    reply
                        .send(Ok(json!({"attached":true})))
                        .map_err(|_| failure(-32001, "Byte stream attachment cancelled"))?;
                    break output;
                }
                Ok(Some(Command::Upgrade(options, reply))) => {
                    socket = self.upgrade(socket, &options, reply).await?
                }
                Ok(None) | Err(_) => return Ok(()),
            }
        };
        self.relay(socket, output).await
    }

    async fn relay(&mut self, mut socket: Socket, output: Writer) -> Result<(), GuestError> {
        let mut bytes = 0;
        loop {
            let command = match &mut socket {
                Socket::Plain(socket) => {
                    relay::pump(
                        socket,
                        &mut self.commands,
                        &mut self.input,
                        &output,
                        &mut bytes,
                        true,
                    )
                    .await?
                }
                Socket::Tls(socket) => {
                    relay::pump(
                        socket.as_mut(),
                        &mut self.commands,
                        &mut self.input,
                        &output,
                        &mut bytes,
                        false,
                    )
                    .await?
                }
            };
            let Some((options, reply)) = command else {
                return Ok(());
            };
            socket = self.upgrade(socket, &options, reply).await?;
        }
    }

    async fn upgrade(
        &self,
        socket: Socket,
        options: &Value,
        mut reply: Reply,
    ) -> Result<Socket, GuestError> {
        let Socket::Plain(socket) = socket else {
            let _ = reply.send(Err(failure(
                -32009,
                "Byte stream is already encrypted with TLS",
            )));
            return Ok(socket);
        };
        let upgrade = async {
            let tls = tls::connect(socket, &self.endpoint, options)
                .await
                .map_err(|message| failure(-32007, message))?;
            let host = self.app.state::<Plugins>();
            host.verify_byte_certificate(
                &self.app,
                &self.plugin,
                self.peer.label(),
                tls.review.as_ref(),
                &self.revision,
                self.permission,
            )
            .await?;
            host.assert_extension(&self.app, &self.plugin, &self.revision)?;
            Ok::<_, GuestError>(tls)
        };
        let result = tokio::select! {
            biased;
            _ = reply.closed() => return Err(failure(-32001, "Byte stream TLS upgrade cancelled")),
            result = upgrade => result,
        };
        match result {
            Ok(tls) => {
                reply
                    .send(Ok(tls.result))
                    .map_err(|_| failure(-32001, "Byte stream TLS upgrade cancelled"))?;
                Ok(Socket::Tls(Box::new(tls.socket)))
            }
            Err(error) => {
                let _ = reply.send(Err(error));
                Err(failure(-32014, "Byte stream TLS upgrade failed"))
            }
        }
    }
}

pub(super) fn same_endpoint(resource: &Value, canonical: &str) -> bool {
    resource.as_str().is_some_and(|value| {
        Endpoint::parse(value).is_ok_and(|endpoint| endpoint.name == canonical)
    })
}

fn exact_declaration(plugin: &InstalledPlugin, name: &str) -> bool {
    declarations(plugin).any(|(permission, resources)| {
        permission == "network.stream"
            && resources
                .iter()
                .any(|resource| same_endpoint(resource, name))
    })
}

fn has_stream_permission(plugin: &InstalledPlugin) -> bool {
    declarations(plugin).any(|(permission, _)| permission == "network.stream")
}

fn failure(code: i32, message: impl Into<String>) -> GuestError {
    GuestError {
        code,
        message: message.into(),
    }
}

fn denied() -> GuestError {
    failure(
        -32007,
        "Byte stream permission or runtime binding is invalid",
    )
}

struct Contract {
    connect: jsonschema::Validator,
    host_connect: jsonschema::Validator,
    handle: jsonschema::Validator,
    upgrade: jsonschema::Validator,
}

fn contract() -> Result<&'static Contract, String> {
    static CONTRACT: OnceLock<Result<Contract, String>> = OnceLock::new();
    CONTRACT
        .get_or_init(|| {
            let base = crate::plugins::package::contract_schema()?;
            let build = |name: &str| {
                let mut schema = base.clone();
                schema["$ref"] = json!(format!("#/$defs/{name}"));
                jsonschema::draft202012::options()
                    .offline()
                    .should_validate_formats(true)
                    .build(&schema)
                    .map_err(|error| error.to_string())
            };
            Ok(Contract {
                connect: build("ByteStreamConnectRequest")?,
                host_connect: build("HostByteStreamConnectRequest")?,
                handle: build("ByteStreamHandleRequest")?,
                upgrade: build("ByteStreamUpgradeTlsRequest")?,
            })
        })
        .as_ref()
        .map_err(Clone::clone)
}
