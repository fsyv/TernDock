use std::{
    convert::Infallible,
    net::SocketAddr,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use http_body_util::{BodyExt, Full, Limited};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Bytes, Incoming},
    header,
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tauri::{AppHandle, Manager};
use tokio::{
    net::TcpListener,
    task::{JoinHandle, JoinSet},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

#[cfg(windows)]
use super::agent;
use super::{Scope, files, renderer};
use crate::app_lock::AppLock;

pub(super) const PATH: &str = "/mcp";
const BODY_LIMIT: usize = 4 * 1024 * 1024;
const PROTOCOL_VERSION: &str = "2025-11-25";
const MAX_CONNECTIONS: usize = 32;
// A desktop batch may wait for approval (110 s), run up to 12 waits
// (60 s), then capture the resulting frame.
const IO_TIMEOUT: Duration = Duration::from_secs(225);

type Reply = Response<Full<Bytes>>;

#[derive(Clone)]
pub(super) enum Endpoint {
    External(Arc<Scope>),
    #[cfg(windows)]
    Agent(Arc<agent::Tools>),
}

impl Endpoint {
    fn authorized(&self, token: &str) -> bool {
        match self {
            Self::External(scope) => {
                scope.active.load(Ordering::Acquire)
                    && bool::from(token.as_bytes().ct_eq(scope.token.lock().unwrap().as_bytes()))
            }
            #[cfg(windows)]
            Self::Agent(tools) => tools.authorized(token),
        }
    }

    fn revision(&self) -> u64 {
        match self {
            Self::External(scope) => scope.privacy_revision(),
            #[cfg(windows)]
            Self::Agent(_) => 0,
        }
    }
}

pub(super) struct Listener {
    local: SocketAddr,
    cancel: CancellationToken,
    task: Option<JoinHandle<()>>,
    _registration: crate::loopback_control::Registration,
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl Listener {
    pub(super) async fn start(
        app: AppHandle,
        address: SocketAddr,
        scope: Arc<Scope>,
    ) -> Result<Self, String> {
        Self::bind(app, address, Endpoint::External(scope)).await
    }

    pub(super) async fn bind(
        app: AppHandle,
        address: SocketAddr,
        endpoint: Endpoint,
    ) -> Result<Self, String> {
        let socket = TcpListener::bind(address)
            .await
            .map_err(|error| error.to_string())?;
        let local = socket.local_addr().map_err(|error| error.to_string())?;
        let cancel = CancellationToken::new();
        let lifetime = cancel.clone();
        let task = tokio::spawn(async move {
            let mut clients = JoinSet::new();
            loop {
                tokio::select! {
                    _ = lifetime.cancelled() => break,
                    _ = clients.join_next(), if !clients.is_empty() => {},
                    accepted = socket.accept(), if clients.len() < MAX_CONNECTIONS => {
                        let Ok((stream, _peer)) = accepted else { break };
                        let endpoint = endpoint.clone();
                        let app = app.clone();
                        clients.spawn(async move {
                            let requests = service_fn(|request| {
                                handle(request, local, app.clone(), endpoint.clone())
                            });
                            let connection = http1::Builder::new().keep_alive(false)
                                .serve_connection(TokioIo::new(stream), requests);
                            let _ = timeout(IO_TIMEOUT, connection).await;
                        });
                    }
                }
            }
        });
        Ok(Self {
            local,
            cancel,
            task: Some(task),
            _registration: crate::loopback_control::register(local.port()),
        })
    }

    pub(super) fn address(&self) -> SocketAddr {
        self.local
    }

    pub(super) async fn stop(&mut self) {
        self.cancel.cancel();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }
}

fn header_host_allowed(request: &Request<Incoming>, address: SocketAddr) -> bool {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|host| host.to_str().ok());
    let Some(host) = host.and_then(|host| host.parse::<hyper::http::uri::Authority>().ok()) else {
        return false;
    };
    if host.port_u16().is_some_and(|port| port != address.port()) {
        return false;
    }
    let name = host.host();
    let literal = name
        .trim_start_matches('[')
        .trim_end_matches(']')
        .parse::<std::net::IpAddr>()
        .ok();
    if address.ip().is_loopback() {
        name.eq_ignore_ascii_case("localhost") || literal.is_some_and(|ip| ip.is_loopback())
    } else {
        literal.is_some_and(|ip| address.ip().is_unspecified() || ip == address.ip())
    }
}

fn response(status: StatusCode, value: Option<Value>) -> Reply {
    let bytes = value
        .map(|value| Bytes::from(value.to_string()))
        .unwrap_or_default();
    let mut reply = Response::new(Full::new(bytes));
    *reply.status_mut() = status;
    reply.headers_mut().insert(
        header::CONTENT_TYPE,
        header::HeaderValue::from_static("application/json"),
    );
    reply.headers_mut().insert(
        header::CACHE_CONTROL,
        header::HeaderValue::from_static("no-store"),
    );
    reply
}

async fn handle(
    request: Request<Incoming>,
    address: SocketAddr,
    app: AppHandle,
    endpoint: Endpoint,
) -> Result<Reply, Infallible> {
    let reply = if request.uri().path() != PATH {
        response(StatusCode::NOT_FOUND, None)
    } else if !header_host_allowed(&request, address)
        || request.headers().contains_key(header::ORIGIN)
    {
        response(StatusCode::FORBIDDEN, None)
    } else {
        let token = request
            .headers()
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| token.len() == 64)
            .unwrap_or_default()
            .to_owned();
        if !endpoint.authorized(&token) {
            response(StatusCode::UNAUTHORIZED, None)
        } else if app.state::<AppLock>().require_unlocked().is_err() {
            response(StatusCode::FORBIDDEN, None)
        } else if request.method() != Method::POST {
            response(StatusCode::METHOD_NOT_ALLOWED, None)
        } else if !request
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.split(';').next())
            .is_some_and(|value| value.trim().eq_ignore_ascii_case("application/json"))
        {
            response(StatusCode::UNSUPPORTED_MEDIA_TYPE, None)
        } else {
            let body = Limited::new(request.into_body(), BODY_LIMIT)
                .collect()
                .await;
            match body {
                Ok(body) => match serde_json::from_slice(&body.to_bytes()) {
                    Ok(message)
                        if endpoint.authorized(&token)
                            && app.state::<AppLock>().require_unlocked().is_ok() =>
                    {
                        match &endpoint {
                            Endpoint::External(scope) => scope.record_activity(),
                            #[cfg(windows)]
                            Endpoint::Agent(_) => {}
                        }
                        let privacy_revision = endpoint.revision();
                        #[cfg(target_os = "macos")]
                        let audit = match &endpoint {
                            Endpoint::External(scope) => {
                                scope.audit.begin(&message, scope.permission_mode())
                            }
                        };
                        let result = dispatch(message, &app, &endpoint).await;
                        #[cfg(target_os = "macos")]
                        if let Some(call) = audit {
                            call.finish(result.as_ref());
                        }
                        if privacy_revision != endpoint.revision()
                            || !endpoint.authorized(&token)
                            || app.state::<AppLock>().require_unlocked().is_err()
                        {
                            return Ok(response(StatusCode::UNAUTHORIZED, None));
                        }
                        response(
                            if result.is_some() {
                                StatusCode::OK
                            } else {
                                StatusCode::ACCEPTED
                            },
                            result,
                        )
                    }
                    Ok(_) => response(StatusCode::UNAUTHORIZED, None),
                    Err(_) => response(
                        StatusCode::BAD_REQUEST,
                        Some(rpc_error(Value::Null, -32700, "Parse error")),
                    ),
                },
                Err(_) => response(StatusCode::PAYLOAD_TOO_LARGE, None),
            }
        }
    };
    Ok(reply)
}

pub(super) fn rpc_error(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}})
}

pub(super) fn initialize(params: &Value, app_version: &str) -> Value {
    let protocol = params["protocolVersion"].as_str().filter(|version| {
        matches!(*version, "2025-11-25" | "2025-06-18" | "2025-03-26" | "2024-11-05" | "2024-10-07")
    }).unwrap_or(PROTOCOL_VERSION);
    json!({"protocolVersion":protocol, "serverInfo":{"name":"terndock","version":crate::windows_version::display(app_version)},
           "capabilities":{"tools":{"listChanged":false}}})
}

async fn dispatch(message: Value, app: &AppHandle, endpoint: &Endpoint) -> Option<Value> {
    if message["jsonrpc"] != "2.0" || !message["method"].is_string() {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let id = message.get("id")?.clone();
    if !id.is_string() && !id.is_number() {
        return Some(rpc_error(Value::Null, -32600, "Invalid Request"));
    }
    let params = &message["params"];
    let result = match message["method"].as_str() {
        Some("initialize") => initialize(params, &app.package_info().version.to_string()),
        Some("ping") => json!({}),
        Some("tools/list") => {
            let tools = match endpoint {
                Endpoint::External(_) => &*super::catalog::TOOLS,
                #[cfg(windows)]
                Endpoint::Agent(_) => &*agent::CATALOG,
            };
            json!({"tools":tools.iter().map(|tool| &tool.info).collect::<Vec<_>>()})
        }
        Some("tools/call") => {
            let arguments = &params["arguments"];
            let scope = match endpoint {
                Endpoint::External(scope) => scope,
                #[cfg(windows)]
                Endpoint::Agent(tools) => {
                    let Some(tool) = agent::CATALOG.iter().find(|tool| tool.info["name"] == params["name"]) else {
                        return Some(rpc_error(id, -32602, "Unknown tool"));
                    };
                    return Some(match tools.call(tool, arguments).await {
                        Ok(value) => json!({"jsonrpc":"2.0","id":id,"result":text_content(value)}),
                        Err(error) => rpc_error(id, -32000, &error),
                    });
                }
            };
            if params["name"] == "terminal_execute" {
                return Some(match renderer::terminal_execute(app, scope, arguments).await {
                    Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    Err(error) => rpc_error(id, -32000, &error),
                });
            }
            if let Some(tool @ ("remote_desktop_read_screen" | "remote_desktop_act")) = params["name"].as_str() {
                return Some(match super::screen::external(app, scope, tool, arguments).await {
                    Ok(result) => json!({"jsonrpc":"2.0","id":id,"result":result}),
                    Err(error) => rpc_error(id, -32000, &error),
                });
            }
            let result = match params["name"].as_str() {
                Some("get_environment") if arguments["desktopOnly"] == true => scope.desktop_environment(app).await,
                Some("get_environment") => scope.environment(app).await,
                Some("terminal_read_context") => {
                    renderer::terminal_context(app, scope, arguments).await
                }
                Some("vault_hosts_list") => renderer::vault_hosts(app, scope, arguments).await,
                Some("host_open") => renderer::host_open(app, scope, arguments).await,
                Some("session_close") => renderer::session_close(app, scope, arguments).await,
                Some(tool @ ("session_reconnect" | "session_recover")) => {
                    super::session_recovery::request(app, scope, tool, arguments).await
                }
                Some(tool @ ("portforward_rules_list" | "portforward_tunnels_list")) => {
                    renderer::port_forward_list(app, scope, tool).await
                }
                Some(tool @ ("sftp_list" | "sftp_read_file" | "sftp_stat" | "sftp_home")) => {
                    files::sftp_read(app, scope, tool, arguments).await
                }
                Some(tool @ ("sftp_download" | "sftp_upload")) => {
                    files::sftp_transfer(app, scope, tool, arguments).await
                }
                Some(
                    tool @ ("sftp_write_file" | "sftp_mkdir" | "sftp_delete" | "sftp_rename"
                    | "sftp_chmod"),
                ) => files::sftp_write(app, scope, tool, arguments).await,
                Some(name) => match super::catalog::vault_tool(name) {
                    Some(tool) => tool.run_vault(app, scope, arguments).await,
                    None => return Some(rpc_error(id, -32602, "Unknown tool")),
                },
                None => return Some(rpc_error(id, -32602, "Unknown tool")),
            };
            match result {
                Ok(content) => text_content(content),
                Err(error) => return Some(rpc_error(id, -32000, &error)),
            }
        }
        _ => return Some(rpc_error(id, -32601, "Method not found")),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}

fn text_content(value: Value) -> Value {
    json!({"content":[{"type":"text","text":value.to_string()}]})
}
