pub(super) mod clipboard_files;
#[cfg(windows)]
pub(super) mod keyboard;
pub(super) mod probe;
mod provider;
mod rdp;
pub(super) mod rdpdr;
pub(super) mod recordings;
pub(super) mod system_client;
mod vnc;

use provider::Provider;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::{SecureRandom, SystemRandom};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;
use tauri::{Emitter, Manager, WebviewWindow, ipc::Channel};
use tokio::{
    net::{TcpListener, TcpStream},
    sync::oneshot,
    time::{Instant, timeout, timeout_at},
};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async_with_config,
    tungstenite::{handshake::server::ErrorResponse, http::StatusCode, protocol::WebSocketConfig},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{app_lock::AppLock, ssh::desktop::Route, terminal::TerminalEvent};

const TOKEN_TTL: Duration = Duration::from_secs(60);
const CERT_TIMEOUT: Duration = Duration::from_secs(120);
type Socket = WebSocketStream<TcpStream>;

// A single bounded pacing delay, never a queued input. WebKit can throttle
// JS timers in a hidden session even when the web view is not suspended.
#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn remote_input_delay(window: WebviewWindow, ms: u16) -> Result<(), String> {
    if !crate::desktop_tray::is_session_window(window.label()) || !(1..=250).contains(&ms) {
        return Err("Invalid remote input delay".into());
    }
    tokio::time::sleep(Duration::from_millis(ms.into())).await;
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    session_id: Option<String>,
    protocol: String,
    #[serde(alias = "host")]
    hostname: String,
    port: Option<u16>,
    connect_timeout_ms: Option<u64>,
    timeout_ms: Option<u64>,
    load_balance_info: Option<String>,
    banner_check: Option<bool>,
    allow_legacy_tls: Option<bool>,
    security_mode: Option<String>,
    ignore_cert_errors: Option<bool>,
    #[serde(default)]
    known_cert_fingerprints: Vec<String>,
    expected_cert_fingerprint: Option<String>,
    username: Option<String>,
    password: Option<String>,
    shared: Option<bool>,
    read_only: Option<bool>,
    view_only: Option<bool>,
    quality: Option<String>,
    vnc_quality: Option<i32>,
    vnc_compression_level: Option<i32>,
    #[serde(flatten)]
    route: Route,
}

impl Config {
    fn port(&self) -> u16 {
        Provider::resolve(&self.protocol).map_or(0, |provider| provider.port(self.port))
    }

    fn handshake_timeout(&self) -> Duration {
        Duration::from_millis(
            self.connect_timeout_ms
                .or(self.timeout_ms)
                .filter(|time| *time > 0)
                .unwrap_or(20000)
                .min(120000),
        )
    }

    fn trusts(&self, fingerprint: &str) -> bool {
        let fingerprint = hex_fingerprint(fingerprint);
        fingerprint.len() == 64
            && self
                .known_cert_fingerprints
                .iter()
                .any(|known| hex_fingerprint(known).eq_ignore_ascii_case(&fingerprint))
    }
}

fn hex_fingerprint(value: &str) -> String {
    let value = value.trim();
    let value = value
        .split_once(':')
        .filter(|(prefix, _)| {
            prefix.eq_ignore_ascii_case("sha256") || prefix.eq_ignore_ascii_case("sha-256")
        })
        .map_or(value, |(_, hex)| hex);
    value.chars().filter(char::is_ascii_hexdigit).collect()
}

struct Session {
    #[cfg(any(windows, target_os = "macos"))]
    connection_id: Uuid,
    id: String,
    window: WebviewWindow,
    config: Config,
    output: Channel<TerminalEvent>,
    stop: CancellationToken,
    decision: Mutex<Option<(Uuid, oneshot::Sender<bool>)>>,
}

impl Session {
    fn emit(&self, channel: &str, mut payload: Value) {
        payload["sessionId"] = json!(self.id);
        let _ = self.window.emit_to(self.window.label(), channel, payload);
    }

    fn status(&self, status: &str, error: Option<&str>) {
        self.emit(
            "netcatty:remote-desktop:status",
            json!({ "status": status, "error": error }),
        );
    }

    async fn verify_certificate(&self, mut info: Value) -> Result<(), String> {
        let fingerprint = info["fingerprintSha256"].as_str().unwrap_or_default();
        self.emit(
            "netcatty:remote-desktop:status",
            json!({
                "status": "cert-verify", "fingerprintSha256": fingerprint,
            }),
        );
        if self.config.ignore_cert_errors == Some(true) || self.config.trusts(fingerprint) {
            return Ok(());
        }
        let request = Uuid::new_v4();
        let (reply, receive) = oneshot::channel();
        *self.decision.lock().map_err(display)? = Some((request, reply));
        info["requestId"] = json!(request);
        info["protocol"] = json!(self.config.protocol);
        info["host"] = json!(self.config.hostname);
        info["port"] = json!(self.config.port());
        info["previousFingerprint"] = json!(self.config.expected_cert_fingerprint);
        self.emit("netcatty:remote-desktop:cert-verify", info);
        let result = timeout(CERT_TIMEOUT, receive).await;
        self.decision.lock().map_err(display)?.take();
        match result {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => Err("Rejected by user".into()),
            Ok(Err(_)) => Err("Certificate verification request closed".into()),
            Err(_) => Err("Certificate verification timed out".into()),
        }
    }
}

type OwnerKey = (String, String);

#[derive(Default)]
pub struct RemoteDesktops(
    Mutex<HashMap<OwnerKey, Arc<Session>>>,
    Mutex<HashMap<OwnerKey, Arc<CancellationToken>>>,
);

// Bind an approval to one transport, even when a reconnect reuses the same tab.
#[cfg(any(windows, target_os = "macos"))]
#[derive(PartialEq, Eq)]
pub(crate) struct DesktopTarget {
    pub(crate) owner: String,
    pub(crate) connection_id: Uuid,
}

impl RemoteDesktops {
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn capability_target(&self, origin: &str, id: &str) -> Option<DesktopTarget> {
        self.match_target(origin, id, None)
    }

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn match_target(
        &self,
        origin: &str,
        id: &str,
        protocol: Option<&str>,
    ) -> Option<DesktopTarget> {
        let sessions = self.0.lock().ok()?;
        // The original renderer registers screenshots under the tab ID and
        // opens each transport as tabId:connectAttempt:nonce.
        let belongs_to_tab = |session: &Session| {
            !session.stop.is_cancelled()
                && (session.id == id
                    || session
                        .id
                        .strip_prefix(id)
                        .and_then(|suffix| suffix.strip_prefix(':'))
                        .and_then(|suffix| suffix.split_once(':'))
                        .is_some_and(|(attempt, nonce)| {
                            [attempt, nonce].iter().all(|part| {
                                !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())
                            })
                        }))
        };
        let mut candidates = sessions.iter().filter(|((owner, _), session)| {
            (owner == origin || (origin == "main" && owner.starts_with("session-window-")))
                && protocol.is_none_or(|value| value == session.config.protocol)
                && belongs_to_tab(session)
        });
        let ((owner, _), session) = candidates.next()?;
        candidates.next().is_none().then(|| DesktopTarget {
            owner: owner.clone(),
            connection_id: session.connection_id,
        })
    }

    pub fn close_window(&self, owner: &str) {
        let mut sessions = self.0.lock().unwrap();
        sessions.retain(|(window, _), session| {
            if window != owner {
                return true;
            }
            session.stop.cancel();
            false
        });
        self.1.lock().unwrap().retain(|(window, _), probe| {
            if window != owner {
                return true;
            }
            probe.cancel();
            false
        });
    }
}

fn display(error: impl std::fmt::Display) -> String {
    error.to_string()
}

fn app_origin(window: &WebviewWindow) -> Result<String, String> {
    let url = window.url().map_err(display)?;
    if url.scheme() == "tauri" && url.host_str() == Some("localhost") {
        return Ok("tauri://localhost".into());
    }
    if matches!(url.scheme(), "http" | "https")
        && matches!(
            url.host_str(),
            Some("tauri.localhost" | "localhost" | "127.0.0.1")
        )
    {
        return Ok(url.origin().ascii_serialization());
    }
    Err("Remote desktop requires a local application window".into())
}

fn rejection(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    response
}

async fn authorize(
    listener: TcpListener,
    session: &Session,
    origin: &str,
    ticket: &str,
) -> Result<Socket, String> {
    let deadline = Instant::now() + TOKEN_TTL;
    loop {
        let (stream, _) = timeout_at(deadline, listener.accept())
            .await
            .map_err(|_| "Remote desktop connection ticket expired")?
            .map_err(display)?;
        let mut consumed = false;
        let upgrade = accept_hdr_async_with_config(
            stream,
            |request: &tokio_tungstenite::tungstenite::handshake::server::Request, response| {
                if request
                    .headers()
                    .get("origin")
                    .and_then(|header| header.to_str().ok())
                    != Some(origin)
                {
                    return Err(rejection(StatusCode::FORBIDDEN));
                }
                if request.uri().path() != "/rd" {
                    return Err(rejection(StatusCode::NOT_FOUND));
                }
                let fields: Vec<_> = url::form_urlencoded::parse(
                    request.uri().query().unwrap_or_default().as_bytes(),
                )
                .collect();
                let field = |name| {
                    fields
                        .iter()
                        .find(|(key, _)| key == name)
                        .map(|(_, value)| value.as_ref())
                };
                let Some(provided) = field("token").filter(|token| !token.is_empty()) else {
                    return Err(rejection(StatusCode::UNAUTHORIZED));
                };
                if field("sessionId") != Some(session.id.as_str()) {
                    return Err(rejection(StatusCode::UNAUTHORIZED));
                }
                consumed = true;
                if !bool::from(provided.as_bytes().ct_eq(ticket.as_bytes())) {
                    return Err(rejection(StatusCode::UNAUTHORIZED));
                }
                Ok(response)
            },
            Some(
                WebSocketConfig::default()
                    .max_message_size(Some(16 * 1024 * 1024))
                    .max_frame_size(Some(16 * 1024 * 1024)),
            ),
        );
        let time = (Instant::now() + Duration::from_secs(4)).min(deadline);
        match timeout_at(time, upgrade).await {
            Ok(Ok(socket)) => return Ok(socket),
            _ if consumed => return Err("Invalid or expired remote desktop ticket".into()),
            _ => {}
        }
    }
}

#[tauri::command]
pub async fn start_remote_desktop(
    window: WebviewWindow,
    mut config: Config,
    output: Channel<TerminalEvent>,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    config.hostname = config.hostname.trim().to_owned();
    config.protocol.make_ascii_lowercase();
    if config.hostname.is_empty() {
        return Err("Remote desktop hostname is required".into());
    }
    let provider = Provider::resolve(&config.protocol)
        .ok_or_else(|| format!("Unsupported remote desktop protocol: {}", config.protocol))?;
    let origin = app_origin(&window)?;
    let id = config
        .session_id
        .take()
        .map(|id| id.trim().to_owned())
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let owner_key = (window.label().to_owned(), id.clone());
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(display)?;
    let port = listener.local_addr().map_err(display)?.port();
    let mut secret = [0; 32];
    SystemRandom::new().fill(&mut secret).map_err(display)?;
    let ticket = URL_SAFE_NO_PAD.encode(secret);
    let url = format!(
        "ws://127.0.0.1:{port}/rd?{}",
        url::form_urlencoded::Serializer::new(String::new())
            .append_pair("sessionId", &id)
            .append_pair("token", &ticket)
            .finish()
    );
    let protocol = config.protocol.clone();
    let session = Arc::new(Session {
        #[cfg(any(windows, target_os = "macos"))]
        connection_id: Uuid::new_v4(),
        id: id.clone(),
        window: window.clone(),
        config,
        output,
        stop: CancellationToken::new(),
        decision: Mutex::new(None),
    });
    let mut sessions = window
        .state::<RemoteDesktops>()
        .inner()
        .0
        .lock()
        .map_err(display)?;
    if let Some(previous) = sessions.insert(owner_key.clone(), Arc::clone(&session)) {
        previous.stop.cancel();
    }
    drop(sessions);
    let control = crate::loopback_control::register(port);
    tauri::async_runtime::spawn(async move {
        let _control = control;
        let serve = async {
            let mut ws = authorize(listener, &session, &origin, &ticket).await?;
            let result = provider.run(&mut ws, &session).await;
            let _ = timeout(Duration::from_secs(1), ws.close(None)).await;
            result
        };
        let result = tokio::select! {
            biased;
            _ = session.stop.cancelled() => None,
            result = serve => Some(result),
        };
        let state = session.window.state::<RemoteDesktops>();
        let owns_slot = {
            let mut sessions = state.0.lock().unwrap();
            if sessions
                .get(&owner_key)
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                sessions.remove(&owner_key);
                true
            } else {
                false
            }
        };
        if owns_slot {
            crate::ssh::desktop::cancel_prompts(&session.window, &session.id);
            if let Some(Err(error)) = result {
                session.status("error", Some(&error));
            }
            session.status("closed", None);
        }
    });
    Ok(json!({ "sessionId": id, "protocol": protocol, "wsUrl": url, "port": port }))
}

#[tauri::command]
pub fn stop_remote_desktop(window: WebviewWindow, session_id: String) -> Value {
    let state = window.state::<RemoteDesktops>();
    let stopped = state
        .0
        .lock()
        .unwrap()
        .get(&(window.label().to_owned(), session_id))
        .is_some_and(|session| {
            session.stop.cancel();
            true
        });
    json!({"success": stopped})
}

#[tauri::command]
pub fn remote_desktop_certificate(
    window: WebviewWindow,
    request_id: Uuid,
    accepted: bool,
) -> Value {
    let state = window.state::<RemoteDesktops>();
    let sessions = state.0.lock().unwrap();
    for (_, session) in sessions
        .iter()
        .filter(|((owner, _), _)| owner == window.label())
    {
        let mut pending = session.decision.lock().unwrap();
        if pending.as_ref().is_some_and(|(id, _)| *id == request_id)
            && let Some((_, decision)) = pending.take()
        {
            return json!({ "success": decision.send(accepted).is_ok() });
        }
    }
    json!({ "success": false, "error": "Certificate verification request not found or expired" })
}

#[tauri::command]
pub fn remote_desktop_displays(window: WebviewWindow) -> Result<Vec<Value>, String> {
    let primary = window.primary_monitor().map_err(display)?;
    let displays = window.available_monitors().map_err(display)?;
    Ok(displays
        .into_iter()
        .enumerate()
        .map(|(index, monitor)| {
            let scale = monitor.scale_factor();
            let area = monitor.size().to_logical::<i32>(scale);
            let origin = monitor.position().to_logical::<i32>(scale);
            // Logical origins divided by each monitor's own DPI do not share
            // an axis. Keep the original desktop coordinates for RDP layouts.
            let pos = monitor.position();
            let size = monitor.size();
            let is_primary = primary.as_ref().is_some_and(|primary| {
                primary.position() == monitor.position()
                    && primary.size() == monitor.size()
                    && primary.name() == monitor.name()
            });
            json!({ "id": index + 1, "left": origin.x, "top": origin.y, "width": area.width,
            "height": area.height, "scaleFactor": scale, "isPrimary": is_primary,
            "pixelBounds": { "left": pos.x, "top": pos.y, "width": size.width, "height": size.height } })
        })
        .collect())
}
