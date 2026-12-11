use std::{
    borrow::Cow,
    collections::HashMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use netcatty_windows_webview::sandbox::{self, Asset};
use serde_json::{Value, json};
use tauri::{
    AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, webview::NewWindowResponse,
};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::{
    app_lock::AppLock,
    plugins::{package::VerifiedPackage, store::InstalledPlugin},
};

const RPC_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) struct Guest {
    window: WebviewWindow,
    peer: Arc<Peer>,
    _profile: tempfile::TempDir,
}

pub(super) struct Peer {
    app: AppHandle,
    label: String,
    plugin: InstalledPlugin,
    live: AtomicBool,
    next: AtomicU64,
    pending: Mutex<HashMap<u64, oneshot::Sender<Result<Value, String>>>>,
    inbound: Mutex<HashMap<String, CancellationToken>>,
    pub(super) streams: super::streams::Streams,
    ready: Mutex<Option<oneshot::Sender<Result<(), String>>>>,
    requests: Arc<Semaphore>,
    view_updates: mpsc::Sender<Value>,
}

impl Guest {
    pub(super) async fn start(
        app: &AppHandle,
        plugin: InstalledPlugin,
        package: VerifiedPackage,
        environment: Value,
        features: Vec<String>,
    ) -> Result<Self, String> {
        let entry = plugin
            .manifest
            .pointer("/main/browser")
            .and_then(Value::as_str)
            .ok_or("Plugin does not provide a browser entry point")?;
        let nonce = Uuid::new_v4().simple().to_string();
        let label = format!("plugin-runtime-{nonce}");
        let origin = format!("https://netcatty-plugin-{nonce}.invalid/");
        let page: url::Url = format!("{origin}index.html")
            .parse::<url::Url>()
            .map_err(error)?;
        let mut entry_url: url::Url = origin.parse::<url::Url>().map_err(error)?;
        entry_url
            .path_segments_mut()
            .map_err(|_| "Invalid plugin origin")?
            .clear()
            .push("package")
            .extend(entry.split('/'));
        let configuration = json!({
            "entryUrl": entry_url,
            "pluginId": plugin.id,
            "pluginVersion": plugin.active_version,
            "netcattyVersion": app.package_info().version.to_string(),
            "apiVersion": super::API_VERSION,
            "enabledFeatures": features,
            "environment": environment,
        });
        let media = rendered_html(&nonce, &configuration);
        let root: PathBuf = app
            .path()
            .app_cache_dir()
            .map_err(error)?
            .join("plugin-runtime");
        std::fs::create_dir_all(&root).map_err(error)?;
        let profile = tempfile::Builder::new()
            .prefix("browser-")
            .tempdir_in(root)
            .map_err(error)?;
        let allowed_page = page.clone();
        let window = WebviewWindowBuilder::new(app, &label, WebviewUrl::External("about:blank".parse().unwrap()))
            .visible(false)
            .focused(false)
            .focusable(false)
            .skip_taskbar(true)
            .devtools(false)
            .disable_drag_drop_handler()
            .data_directory(profile.path().to_owned())
            .incognito(true)
            .additional_browser_args("--proxy-server=http://127.0.0.1:9 --proxy-bypass-list=<-loopback> --disable-background-networking --force-webrtc-ip-handling-policy=disable_non_proxied_udp")
            .on_navigation(move |url| url == &allowed_page || url.as_str() == "about:blank")
            .on_new_window(|_, _| NewWindowResponse::Deny)
            .build().map_err(error)?;
        let (ready, initialized) = oneshot::channel();
        let (view_updates, mut incoming) = mpsc::channel(256);
        let peer = Arc::new(Peer {
            app: app.clone(),
            label,
            plugin,
            live: AtomicBool::new(true),
            next: AtomicU64::new(1),
            pending: Mutex::default(),
            inbound: Mutex::default(),
            streams: super::streams::Streams::default(),
            ready: Mutex::new(Some(ready)),
            requests: Arc::new(Semaphore::new(256)),
            view_updates,
        });
        let recipient = Arc::downgrade(&peer);
        tauri::async_runtime::spawn(async move {
            while let Some(params) = incoming.recv().await {
                let Some(peer) = recipient.upgrade() else {
                    break;
                };
                if !peer.live.load(Ordering::Acquire) {
                    break;
                }
                if peer.app.state::<AppLock>().require_unlocked().is_ok() {
                    let _ = peer.app.state::<super::Plugins>().update_view(
                        &peer.app,
                        &peer.plugin,
                        &peer.label,
                        &params,
                    );
                }
            }
        });
        let guest = Self {
            window,
            peer,
            _profile: profile,
        };
        let (attached, attachment) = oneshot::channel();
        let reader = app.clone();
        let receiver = guest.peer.clone();
        guest
            .window
            .with_webview(move |window| {
                let result = sandbox::attach(
                    &window.controller(),
                    origin,
                    move |path| asset(&reader, &package, &media, path),
                    move |message| receiver.receive(message),
                )
                .map_err(error);
                let _ = attached.send(result);
            })
            .map_err(error)?;
        wait_for(attachment, "WebView sandbox", RPC_TIMEOUT).await?;
        guest.window.navigate(page).map_err(error)?;
        wait_for(initialized, "plugin entry point", RPC_TIMEOUT).await?;
        let handshake = guest
            .request("plugin.initialize", json!({}), RPC_TIMEOUT)
            .await?;
        if handshake["pluginId"] != guest.peer.plugin.id
            || handshake["pluginVersion"] != guest.peer.plugin.active_version
            || handshake["apiVersion"] != super::API_VERSION
            || handshake["enabledFeatures"] != json!(features)
        {
            return Err("Plugin runtime returned a different identity".into());
        }
        guest
            .request(
                "plugin.activate",
                json!({"environment": environment}),
                RPC_TIMEOUT,
            )
            .await?;
        Ok(guest)
    }

    pub(super) async fn call(&self, method: &str, params: Value) -> Result<Value, String> {
        self.request(method, params, RPC_TIMEOUT).await
    }

    pub(super) async fn invoke_ai_tool(&self, params: Value) -> Result<Value, String> {
        self.request("plugin.ai.invokeTool", params, Duration::from_secs(45)).await
    }

    pub(super) async fn execute_command(
        &self,
        params: Value,
        interactive: bool,
    ) -> Result<Value, String> {
        if interactive {
            self.request("plugin.command.execute", params, Duration::from_secs(180)).await
        } else {
            self.call("plugin.command.execute", params).await
        }
    }

    pub(super) async fn provide(&self, params: Value, deadline_ms: u64) -> Result<Value, String> {
        self.request(
            "provider.invoke",
            params,
            Duration::from_millis(deadline_ms),
        )
        .await
    }

    pub(super) fn notify(&self, method: &str, params: Value) -> Result<(), String> {
        self.peer
            .send(json!({"jsonrpc":"2.0","method":method,"params":params}))
    }

    pub(super) fn identity(&self) -> &str {
        &self.peer.label
    }

    pub(super) fn peer(&self) -> &Arc<Peer> {
        &self.peer
    }

    async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, String> {
        let id = self.peer.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        self.peer.pending.lock().unwrap().insert(id, tx);
        let pending = PendingCall {
            peer: &self.peer,
            id,
        };
        self.peer.send(
            json!({"jsonrpc":"2.0", "id":id, "method":method, "params":params,
                "cancellationId":format!("rust-{id}")}),
        )?;
        let result = wait_for(rx, method, timeout).await;
        drop(pending);
        result
    }

    pub(super) async fn stop(&self) {
        let _ = self
            .request("plugin.deactivate", Value::Null, Duration::from_secs(3))
            .await;
        self.close();
    }

    pub(super) fn close(&self) {
        if self.peer.live.swap(false, Ordering::AcqRel) {
            self.peer.pending.lock().unwrap().clear();
            for (_, request) in self.peer.inbound.lock().unwrap().drain() {
                request.cancel();
            }
            self.peer.streams.close();
            if let Some(host) = self.peer.app.try_state::<super::Plugins>() {
                host.byte_streams.release(None, Some(&self.peer.label));
                if host.badges.release_runtime(&self.peer.label) {
                    host.emit_badges(&self.peer.app, false);
                }
            }
            let _ = self.window.destroy();
        }
    }
}

impl Drop for Guest {
    fn drop(&mut self) {
        self.close();
    }
}

struct PendingCall<'a> {
    peer: &'a Peer,
    id: u64,
}
impl Drop for PendingCall<'_> {
    fn drop(&mut self) {
        let waiting = self.peer.pending.lock().unwrap().remove(&self.id).is_some();
        if waiting && self.peer.live.load(Ordering::Acquire) {
            let _ = self
                .peer
                .send(json!({"jsonrpc":"2.0", "method":"$/cancelRequest",
                "params":{"cancellationId":format!("rust-{}",self.id)}}));
        }
    }
}

impl Peer {
    pub(super) fn label(&self) -> &str {
        &self.label
    }

    fn receive(self: &Arc<Self>, raw: &str) {
        if !self.live.load(Ordering::Acquire) {
            return;
        }
        let Ok(message) = serde_json::from_str::<Value>(raw) else {
            return;
        };
        let Some(payload) = message.get("netcattyGuest") else {
            return;
        };
        if let Some(frame) = payload.get("frame") {
            self.streams.accept(self, frame);
            return;
        }
        if let Some(kind) = payload["type"].as_str() {
            if let Some(ready) = self.ready.lock().unwrap().take() {
                let result = if kind == "ready" {
                    Ok(())
                } else {
                    Err(payload["message"]
                        .as_str()
                        .unwrap_or("Plugin runtime failed to load")
                        .to_owned())
                };
                let _ = ready.send(result);
            }
            return;
        }
        if payload["jsonrpc"] != "2.0" {
            return;
        }
        let id = payload.get("id").and_then(Value::as_u64);
        if let Some(method) = payload.get("method").and_then(Value::as_str) {
            if method == "$/cancelRequest" {
                if let Some(cancel_id) = payload["params"]["cancellationId"].as_str()
                    && let Some(request) = self.inbound.lock().unwrap().get(cancel_id)
                {
                    request.cancel();
                }
            } else if method == "views.postMessage" && id.is_none() {
                let _ = self.view_updates.try_send(payload["params"].clone());
            } else {
                self.call_host(
                    id,
                    method.to_owned(),
                    payload["params"].clone(),
                    payload["cancellationId"]
                        .as_str()
                        .filter(|value| !value.is_empty() && value.len() <= 128)
                        .map(str::to_owned),
                );
            }
        } else if let Some(id) = id
            && let Some(reply) = self.pending.lock().unwrap().remove(&id)
        {
            let result = if let Some(result) = payload.get("result") {
                Ok(result.clone())
            } else {
                Err(payload["error"]["message"]
                    .as_str()
                    .unwrap_or("Plugin RPC failed")
                    .to_owned())
            };
            let _ = reply.send(result);
        }
    }

    fn call_host(
        self: &Arc<Self>,
        id: Option<u64>,
        method: String,
        params: Value,
        cancel_id: Option<String>,
    ) {
        let Ok(permit) = self.requests.clone().try_acquire_owned() else {
            if let Some(id) = id {
                let _ = self.send(json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32009,"message":"Plugin host is busy"}}));
            }
            return;
        };
        let cancellation = CancellationToken::new();
        if let Some(cancel_id) = &cancel_id {
            let mut inbound = self.inbound.lock().unwrap();
            if inbound.contains_key(cancel_id) {
                if let Some(id) = id {
                    let _ = self.send(json!({"jsonrpc":"2.0", "id":id, "error":{"code":-32600,"message":"Duplicate plugin cancellation ID"}}));
                }
                return;
            }
            inbound.insert(cancel_id.clone(), cancellation.clone());
        }
        let peer = self.clone();
        tauri::async_runtime::spawn(async move {
            let _permit = permit;
            if !peer.live.load(Ordering::Acquire) {
                return;
            }
            let host = peer.app.state::<super::Plugins>();
            let result = tokio::select! {
                biased;
                _ = cancellation.cancelled() => Err(super::GuestError { code: -32002, message: "Plugin host request was cancelled".into() }),
                result = host.guest_call(&peer.app, &peer.plugin, &peer, &method, &params) => result,
            };
            if let Some(cancel_id) = &cancel_id {
                peer.inbound.lock().unwrap().remove(cancel_id);
            }
            if let Some(id) = id {
                let answer = match result {
                    Ok(result) => json!({"jsonrpc":"2.0", "id":id, "result":result}),
                    Err(error) => {
                        json!({"jsonrpc":"2.0", "id":id, "error":{"code":error.code,"message":error.message}})
                    }
                };
                let _ = peer.send(answer);
            }
        });
    }

    pub(super) fn send(&self, payload: Value) -> Result<(), String> {
        let window = self
            .app
            .get_webview_window(&self.label)
            .ok_or("Plugin window closed")?;
        let data = json!({"netcattyGuest":payload}).to_string();
        window
            .with_webview(move |platform| {
                let _ = sandbox::send(&platform.controller(), &data);
            })
            .map_err(error)
    }
}

async fn wait_for<T>(
    rx: oneshot::Receiver<Result<T, String>>,
    label: &str,
    timeout: Duration,
) -> Result<T, String> {
    tokio::time::timeout(timeout, rx)
        .await
        .map_err(|_| format!("Timed out waiting for {label}"))?
        .map_err(|_| format!("Plugin closed during {label}"))?
}

fn rendered_html(nonce: &str, config: &Value) -> Asset {
    let inline = config
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    let body = format!(
        r#"<!doctype html><meta charset="UTF-8"><script nonce="{nonce}" type="importmap">{{"imports":{{"@netcatty/plugin-sdk":"/assets/sdk.js","@netcatty/plugin-contract":"/assets/contract.js"}}}}</script><script id="netcatty-plugin-config" nonce="{nonce}" type="application/json">{inline}</script><script type="module" src="/assets/runtime.js"></script>"#
    );
    Asset {
        body: Cow::Owned(body.into_bytes()),
        headers: format!(
            "{}\r\nContent-Security-Policy: default-src 'none'; script-src 'self' 'nonce-{nonce}'; img-src 'self'; connect-src 'none'; object-src 'none'; worker-src 'none'; frame-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\nPermissions-Policy: camera=(), microphone=(), geolocation=(), display-capture=(), usb=(), serial=(), hid=(), payment=(), clipboard-read=(), clipboard-write=()",
            headers("text/html; charset=utf-8"),
        ),
    }
}

fn asset(app: &AppHandle, package: &VerifiedPackage, page: &Asset, request: &str) -> Option<Asset> {
    if app.state::<AppLock>().require_unlocked().is_err() || request.contains(['?', '#']) {
        return None;
    }
    if request == "index.html" {
        return Some(Asset {
            body: page.body.clone(),
            headers: page.headers.clone(),
        });
    }
    if let Some(name) = request.strip_prefix("assets/")
        && name.ends_with(".js")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
    {
        let asset = app.asset_resolver().get(format!("plugin-guest/{name}"))?;
        return Some(Asset {
            body: Cow::Owned(asset.bytes().to_vec()),
            headers: headers("text/javascript; charset=utf-8"),
        });
    }
    let name = percent_encoding::percent_decode_str(request.strip_prefix("package/")?)
        .decode_utf8()
        .ok()?;
    let mime = match name.rsplit_once('.').map(|(_, ext)| ext) {
        Some("mjs" | "js") => "text/javascript; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("wasm") => "application/wasm",
        Some("png") => "image/png",
        Some("jpeg" | "jpg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("svg") => "image/svg+xml",
        _ => "application/octet-stream",
    };
    let bytes = package.read_file(&name, 50 * 1024 * 1024).ok()?;
    Some(Asset {
        body: Cow::Owned(bytes),
        headers: headers(mime),
    })
}

fn headers(mime: &str) -> String {
    format!(
        "Content-Type: {mime}\r\nCache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\nX-DNS-Prefetch-Control: off\r\nCross-Origin-Resource-Policy: same-origin"
    )
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
