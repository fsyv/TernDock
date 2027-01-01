//! One authenticated adapter process per connection. Players, MCP identities,
//! settings and window lifetimes remain per local session. The WebView never
//! chooses a wire route or receives a media packet.
use super::{Packet, Session, Value, approval, field, finish_adapter, json, surfaces};
use crate::native_bridge::Child;
use crate::native_bridge::transfer::Drops;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::{Duration, Instant},
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;
mod drag;

const LIMIT: usize = 16;
const CONTROL_RESERVE: usize = 12;
const MEDIA_DEPTH: usize = 4;
const KEYFRAME_DEPTH: usize = 12;
// macOS needs space for deltas while opening a new VideoToolbox session.
// Keep all control slots free even during that burst. The steady-state
// limit and the Windows channel capacity do not change.
const LANE_CAPACITY: usize = CONTROL_RESERVE
    + if cfg!(target_os = "macos") { KEYFRAME_DEPTH } else { MEDIA_DEPTH };

#[cfg(target_os = "macos")]
#[derive(Default)]
enum DecoderStartup {
    #[default]
    Idle,
    WaitingForKey,
    Opening { until: Instant, remaining: usize },
}

#[cfg(target_os = "macos")]
impl DecoderStartup {
    const EXTRA_BYTES: usize = 2 * 1024 * 1024;

    fn allow(&mut self, key: bool, queued: usize, bytes: usize, now: Instant) -> bool {
        if key {
            if matches!(self, Self::WaitingForKey) && queued < KEYFRAME_DEPTH {
                *self = Self::Opening {
                    until: now + Duration::from_millis(100),
                    remaining: Self::EXTRA_BYTES,
                };
            }
            return false;
        }
        let Self::Opening { until, remaining } = self else { return false };
        // Once the extra backlog has drained, do not build it a second time.
        if now >= *until || (queued < MEDIA_DEPTH && *remaining < Self::EXTRA_BYTES) {
            *self = Self::Idle;
            return false;
        }
        if queued < MEDIA_DEPTH || queued >= KEYFRAME_DEPTH || bytes > *remaining {
            return false;
        }
        *remaining -= bytes;
        true
    }
}
const BUSY: &str = "桌面连接繁忙，请稍后重试";
const DISCONNECTED: &str = "桌面连接已结束，请重新连接";

#[derive(Clone)]
pub(in crate::sunshine) struct Link {
    view: u32,
    tx: mpsc::Sender<Request>,
    pub(in crate::sunshine) drops: Drops,
    #[cfg(target_os = "macos")]
    pub(in crate::sunshine) app_mix: crate::sunshine::native_mac::AppMix,
}

#[cfg(target_os = "macos")]
impl Link {
    pub(in crate::sunshine) fn shares_connection(&self, other: &Self) -> bool {
        self.tx.same_channel(&other.tx)
    }
}

enum Request {
    Attach {
        parent: u32,
        surface: String,
        new_instance: bool,
        config: Value,
        lane: Lane,
        result: oneshot::Sender<Result<u32, String>>,
    },
    Send {
        view: u32,
        epoch: u64,
        message: Value,
        done: oneshot::Sender<()>,
    },
    Leave(u32),
}

#[derive(Clone, Default)]
struct Exit {
    cancel: CancellationToken,
    reason: Arc<Mutex<Option<String>>>,
}

impl Exit {
    fn terminate(&self, message: &str) {
        *self.reason.lock().unwrap() = Some(message.chars().take(512).collect());
        self.cancel.cancel();
    }
}

struct Lane {
    session: Weak<Session>,
    tx: mpsc::Sender<(u64, Packet)>,
    exit: Exit,
    ceiling: Option<Value>,
    granted: bool,
    epoch: u64,
    lost: Option<Instant>,
    #[cfg(target_os = "macos")]
    startup: DecoderStartup,
    capture: drag::Capture,
}

pub(super) struct Endpoint {
    link: Link,
    rx: mpsc::Receiver<(u64, Packet)>,
    exit: Exit,
    epoch: u64,
}

impl Drop for Endpoint {
    fn drop(&mut self) {
        // If the queue is full the periodic sweep observes the closed receiver.
        let _ = self.link.tx.try_send(Request::Leave(self.link.view));
    }
}

impl Endpoint {
    pub(super) async fn connect(s: &Arc<Session>, input: &Value) -> Result<Self, String> {
        let (tx, rx) = mpsc::channel(LANE_CAPACITY);
        let exit = Exit::default();
        let lane = Lane {
            session: Arc::downgrade(s),
            tx,
            exit: exit.clone(),
            ceiling: None,
            granted: false,
            epoch: 0,
            lost: None,
            #[cfg(target_os = "macos")]
            startup: DecoderStartup::default(),
            capture: Default::default(),
        };
        let parent = s.view.lock().unwrap().adapter_link.clone();
        let config = input["config"].clone();
        let link = if let Some(mut link) = parent {
            let (result, reply) = oneshot::channel();
            link.tx.try_send(Request::Attach {
                parent: link.view, surface: field(input, "nativeSurfaceId")?.to_owned(),
                new_instance: input["nativeNewInstance"] == true,
                config, lane, result,
            }).map_err(|_| BUSY)?;
            link.view = reply.await.map_err(|_| DISCONNECTED)??;
            link
        } else {
            if !input["nativeSurfaceId"].is_null() || !input["nativeParentSessionId"].is_null() {
                return Err(DISCONNECTED.into());
            }
            let id = field(input, "nativePluginId")?;
            let address = field(input, "address")?;
            let port = input["port"].as_u64().and_then(|p| u16::try_from(p).ok())
                .ok_or("无效的扩展端口")?;
            #[cfg(target_os = "macos")]
            use crate::mac_native_plugins::open;
            #[cfg(windows)]
            use crate::plugin_guest::native::open;
            let mut child = open(&s.app, id, address, port).await?;
            if !child.allows_config(&config) { return Err("扩展未声明所请求的权限".into()); }
            // Separate verb so an older viewer cannot silently start a desktop.
            let init = if input["nativeCatalog"] == true { "configureCatalog" } else { "configure" };
            child.send(&json!({"type":init,"config":config})).await?;
            let (tx, requests) = mpsc::channel(256);
            let drops = Drops::default();
            let mut hub = Hub {
                child,
                mac_host: (id == "terndock.remote").then_some(false),
                drops: drops.clone(),
                lanes: HashMap::from([(0, lane)]),
                next_id: 1,
                catalog: None,
                shared: Default::default(),
                paused: false,
            };
            tokio::spawn(async move {
                let reason = hub.drive(requests).await.err().unwrap_or_else(|| DISCONNECTED.into());
                for lane in hub.lanes.values() {
                    lane.exit.terminate(&reason);
                }
                finish_adapter(&mut hub.child).await;
                hub.drops.clear();
            });
            Link {
                view: 0, tx, drops,
                #[cfg(target_os = "macos")]
                app_mix: Default::default(),
            }
        };
        s.view.lock().unwrap().adapter_link = Some(link.clone());
        Ok(Self { link, rx, exit, epoch: 0 })
    }

    pub(super) fn cancel(&self) -> CancellationToken {
        self.exit.cancel.clone()
    }

    pub(super) fn reason(&self) -> String {
        self.exit.reason.lock().unwrap().clone().unwrap_or_else(|| DISCONNECTED.into())
    }

    #[cfg(target_os = "macos")]
    pub(super) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(super) async fn recv(&mut self) -> Option<Packet> {
        let (epoch, packet) = self.rx.recv().await?;
        self.epoch = epoch;
        (!self.exit.cancel.is_cancelled()).then_some(packet)
    }

    pub(super) async fn send(&self, value: &Value) -> Result<(), String> {
        let (done, written) = oneshot::channel();
        self.link.tx.try_send(Request::Send {
            view: self.link.view,
            epoch: self.epoch,
            message: value.clone(),
            done,
        }).map_err(|_| BUSY)?;
        written.await.map_err(|_| self.reason())
    }
}

struct Hub {
    child: Child,
    // Scoped to the connection, even after the desktop window closes.
    mac_host: Option<bool>,
    drops: Drops,
    lanes: HashMap<u32, Lane>,
    next_id: u32,
    catalog: Option<Value>,
    shared: HashMap<&'static str, Value>,
    paused: bool,
}

impl Hub {
    async fn drive(&mut self, mut requests: mpsc::Receiver<Request>) -> Result<(), String> {
        let mut sweep = tokio::time::interval(Duration::from_millis(250));
        let cancel = self.child.cancel.clone();
        while !self.lanes.is_empty() {
            tokio::select! {
                _ = cancel.cancelled() => return Err("桌面扩展已停用".into()),
                _ = sweep.tick() => {
                    let dead: Vec<_> = self.lanes.iter().filter_map(|(&id, lane)| {
                        lane.tx.is_closed().then_some(id)
                    }).collect();
                    for id in dead {
                        self.remove(id, DISCONNECTED, true).await?;
                    }
                }
                req = requests.recv() => match req {
                    None => break,
                    Some(Request::Leave(id)) => self.remove(id, DISCONNECTED, true).await?,
                    Some(Request::Attach { parent, surface, new_instance, config, lane, result }) => {
                        if result.is_closed() { continue; }
                        if !self.child.allows_config(&config) {
                            let _ = result.send(Err("扩展未声明所请求的权限".into()));
                            continue;
                        }
                        let Some(ceiling) = self.sponsor(parent, &surface, new_instance) else {
                            let _ = result.send(Err("原连接不可用或画面已失效".into()));
                            continue;
                        };
                        if self.lanes.len() >= LIMIT || self.next_id == u32::MAX {
                            let _ = result.send(Err("打开的画面过多，请先关闭一个窗口".into()));
                            continue;
                        }
                        let view = self.next_id;
                        self.next_id += 1;
                        let mut request = json!({"type":"openView","view":view,"surfaceId":surface,"config":config});
                        if new_instance { request["newInstance"] = json!(true); }
                        if let Err(e) = Packet::json(&request) {
                            let _ = result.send(Err(e));
                            continue;
                        }
                        self.child.send(&request).await?;
                        self.lanes.insert(view, Lane { ceiling: Some(ceiling), ..lane });
                        if result.send(Ok(view)).is_err() {
                            self.remove(view, DISCONNECTED, true).await?;
                        }
                    }
                    Some(Request::Send { view, epoch, mut message, done }) => {
                        if let Some(lane) = self.lanes.get(&view) {
                            let kind = message["type"].as_str().unwrap_or_default();
                            if kind == "configure" && !self.child.allows_config(&message["config"]) {
                                self.remove(view, "扩展未声明所请求的权限", true).await?;
                                continue;
                            }
                            if kind == "power" && (view != 0 || !self.child.supports("power")) {
                                let _ = done.send(());
                                continue;
                            }
                            let interaction = matches!(kind, "power" | "input" | "assistantInput" | "clipboard"
                                | "selectDisplay" | "window" | "microphone" | "displayLayout" | "transfer" | "shortcut");
                            if !interaction || (lane.granted && !self.paused && lane.epoch == epoch) {
                                if kind == "shortcut" {
                                    self.captured_motion(view,&mut message);
                                    // A chord is a single turn on the adapter. Another view's
                                    // focus or input can never interleave its down/up pairs.
                                    for mut event in super::shortcuts::events(field(&message, "chord")?, self.mac_host == Some(true))? {
                                        if view != 0 { event["view"] = json!(view); }
                                        self.child.send(&event).await?;
                                    }
                                    let _ = done.send(());
                                    continue;
                                }
                                if (kind == "microphone" && cfg!(target_os = "macos"))
                                    || (view != 0 && !matches!(kind, "discover" | "microphone" | "displayLayout" | "transfer")) {
                                    message["view"] = json!(view);
                                } else if let Some(object) = message.as_object_mut() {
                                    object.remove("view");
                                }
                                self.captured_motion(view,&mut message);
                                if let Err(e) = Packet::json(&message) {
                                    self.remove(view, &e, true).await?;
                                    continue;
                                }
                                self.child.send(&message).await?;
                            }
                        }
                        let _ = done.send(());
                    }
                },
                packet = self.child.packets.recv() => {
                    let packet = packet.ok_or(DISCONNECTED)?;
                    self.route(packet).await?;
                }
            }
        }
        Ok(())
    }

    fn sponsor(&self, parent: u32, surface: &str, new_instance: bool) -> Option<Value> {
        if self.paused || !self.catalog.as_ref()?["surfaces"].as_array()?.iter()
            .any(|item| item["id"] == surface) {
            return None;
        }
        let session = self.lanes.get(&parent)?.session.upgrade()?;
        let view = session.view.lock().unwrap();
        surfaces::opening(&view, surface, new_instance)?;
        Some(view.adapter_grant.as_ref()?["permissions"].clone())
    }

    async fn remove(&mut self, id: u32, reason: &str, notify: bool) -> Result<(), String> {
        if let Some(lane) = self.lanes.remove(&id) {
            lane.exit.terminate(reason);
            if notify && (id != 0 || self.catalog.is_some() || !self.lanes.is_empty()) {
                self.child.send(&json!({"type":"closeView","view":id})).await?;
            }
        }
        Ok(())
    }

    async fn route(&mut self, packet: Packet) -> Result<(), String> {
        if packet.0 != 0 {
            let (id, body) = split_media(packet)?;
            if self.paused { return Ok(()); }
            let Some(lane) = self.lanes.get_mut(&id) else { return Ok(()); };
            if !lane.granted {
                return self.remove(id, "扩展在授权前发送画面", true).await;
            }
            if lane.media(body) {
                let mut request = json!({"type":"requestKeyframe"});
                if id != 0 { request["view"] = json!(id); }
                self.child.send(&request).await?;
            }
            return Ok(());
        }
        let mut event = packet.value()?;
        let route = event.as_object_mut().and_then(|o| o.remove("view"))
            .map(|v| v.as_u64().and_then(|n| u32::try_from(n).ok())
                .ok_or("无效的画面编号")).transpose()?;
        if event["type"] == "grant" && route.unwrap_or(0) != 0 {
            // A detached view shares its parent's adapter and host.
            if self.mac_host == Some(true) {
                event["hostPlatform"] = json!("macos");
            } else if let Some(fields) = event.as_object_mut() {
                fields.remove("hostPlatform");
            }
        }
        let kind = event["type"].as_str().ok_or("无效的扩展事件")?;
        if matches!(kind, "error" | "closed") {
            // Never infer a network timeout from translated error text. A
            // rejected approval, a lost view or a busy Host must not wake a PC.
            if route.is_none()
                && let Some(root) = self.lanes.get(&0)
                && let Some(session) = root.session.upgrade()
            {
                let code = root_disconnect_code(root.granted, kind, event["code"].as_str());
                #[cfg(target_os = "macos")]
                let code = diagnose_lan_failure(&session, code).await;
                session.view.lock().unwrap().adapter_network_error = code;
            }
            let reason = event["message"].as_str().unwrap_or("对方已结束共享");
            if let Some(id) = route {
                if let Some(lane) = self.lanes.get(&id).filter(|lane| lane.granted)
                    && let Some(session) = lane.session.upgrade()
                {
                    let finished = ended_app(id, &event, &session.view.lock().unwrap().input);
                    if finished { session.close_if_current(); }
                }
                return self.remove(id, reason, false).await;
            }
            return Err(reason.chars().take(512).collect());
        }
        if kind == "surfaces" {
            if route.is_some() { return Err("画面清单必须属于当前连接".into()); }
            let list = surfaces::catalog(event)?;
            self.catalog = Some(list.clone());
            return self.broadcast(&list).await;
        }
        if kind == "pause" && route.is_none() {
            self.paused = event["paused"].as_bool().ok_or("无效的暂停状态")?;
            if self.paused && event["recovering"] == true {
                self.drops.interrupted();
                // Transfer IDs, screen numbers and window identifiers belong
                // to the original transport, even if its grant is resumed.
                self.catalog = None;
                let prior = std::mem::take(&mut self.shared);
                for mut old in prior.into_values() {
                    match old["type"].as_str() {
                        Some("transfer") => {
                            old["state"] = json!("cancelled");
                            old["result"] = json!("interrupted");
                            old.as_object_mut().unwrap().remove("error");
                        }
                        Some("microphone") => old["enabled"] = json!(false),
                        _ => continue,
                    }
                    self.broadcast(&old).await?;
                }
                self.broadcast(&json!({"type":"surfaces","surfaces":[]})).await?;
            }
            return self.broadcast(&event).await;
        }
        if matches!(kind,"transfer" | "displayLayout" | "microphone") && route.is_none() {
            let key = match kind {
                "transfer" if event["incoming"] == true => "incoming",
                "transfer" => "outgoing",
                "microphone" => "microphone",
                _ => "displayLayout",
            };
            let event = super::extras::event(event)?;
            if event["type"] == "transfer" { self.drops.record(&event); }
            if matches!(event["state"].as_str(), Some("complete" | "cancelled")) {
                self.shared.remove(key);
            } else if event["type"] == "displayLayout" {
                self.shared.insert(key, super::extras::layout_snapshot(&event));
            } else {
                self.shared.insert(key,event.clone());
            }
            return self.broadcast(&event).await;
        }
        if route.is_some() && matches!(kind,"power" | "transfer" | "displayLayout" | "microphone" | "pause") {
            return Err("扩展返回的连接事件不应指定窗口".into());
        }
        let id = route.unwrap_or(0);
        let Some(lane) = self.lanes.get_mut(&id) else { return Ok(()); };
        if matches!(kind, "approval" | "grant") {
            let permissions = &event["permissions"];
            if lane.granted || !self.child.allows(permissions)
                || lane.ceiling.as_ref().is_some_and(|limit| !approval::within(permissions, limit)) {
                return self.remove(id, "扩展请求超出授权范围", true).await;
            }
            lane.granted = kind == "grant";
            if lane.granted && id == 0 && self.mac_host.is_some() {
                self.mac_host = Some(event["hostPlatform"] == "macos");
            }
        }
        if !lane.control(&event)
            || (kind == "grant" && self.catalog.as_ref().is_some_and(|list| !lane.control(list)))
            || (kind == "grant" && self.shared.values().any(|event| !lane.control(event)))
        {
            self.remove(id, "该画面未及时响应，请重新打开", true).await?;
        }
        Ok(())
    }

    async fn broadcast(&mut self, event: &Value) -> Result<(), String> {
        let mut stopped = Vec::new();
        for (&id, lane) in &mut self.lanes {
            if !lane.granted {
                if self.paused { stopped.push(id); }
                continue;
            }
            if !lane.control(event) { stopped.push(id); }
        }
        for id in stopped {
            self.remove(id, "画面已中断，请重新打开", true).await?;
        }
        Ok(())
    }
}

fn root_disconnect_code(granted: bool, kind: &str, code: Option<&str>) -> Option<&'static str> {
    match (granted, kind, code) {
        (false, "error", Some("host_busy")) => Some("host_busy"),
        (false, "error", Some("connection_refused")) => Some("connection_refused"),
        (false, "error", Some("network_timeout")) => Some("network_timeout"),
        (false, "error", Some("network_unreachable")) => Some("network_unreachable"),
        (true, "closed", Some("power_disconnected")) => Some("power_disconnected"),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn failed_lan_target(input: &Value, code: Option<&str>) -> Option<std::net::SocketAddrV4> {
    if !matches!(code, Some("network_timeout" | "network_unreachable")) { return None; }
    // The original connection owns this address. Do not accept a substitute
    // address or a permission decision from the extension's error event.
    let ip = crate::native_bridge::desktop_address(input["address"].as_str()?).ok()?;
    let port = u16::try_from(input["port"].as_u64()?).ok()?;
    (ip.is_private() && port != 0).then_some(std::net::SocketAddrV4::new(ip, port))
}

#[cfg(target_os = "macos")]
async fn diagnose_lan_failure(session: &Session, code: Option<&'static str>) -> Option<&'static str> {
    let target = {
        let view = session.view.lock().unwrap();
        if view.stopped || !matches!(view.adapter_approval, approval::Approval::Initial) { return code; }
        failed_lan_target(&view.input, code)
    };
    let Some(target) = target else { return code; };
    let deadline = Instant::now() + Duration::from_millis(500);
    let diagnosis = tokio::task::spawn_blocking(move || {
        if Instant::now() >= deadline { return None; }
        netcatty_macos_login::local_network::denied(target)
    });
    // No view or session locks while Network.framework evaluates the route.
    // A distinct local error prevents the ordinary network-timeout wake path.
    match tokio::time::timeout_at(deadline.into(), diagnosis).await {
        Ok(Ok(Some(true))) => Some("local_network_denied"),
        _ => code,
    }
}

fn ended_app(id: u32, event: &Value, input: &Value) -> bool {
    id != 0 && event["type"] == "closed" && event["code"] == "window_closed"
        && input["nativePluginId"] == "terndock.remote"
        && input["nativeSurfaceId"].as_str().is_some_and(|s| s.starts_with("app:") || s.starts_with("window:"))
}

fn split_media(mut packet: Packet) -> Result<(u32, Packet), String> {
    if matches!(packet.0, 1 | 2) { return Ok((0, packet)); }
    if !matches!(packet.0, 3 | 4) || packet.1.len() <= 4 {
        return Err("无效的画面数据".into());
    }
    let id = u32::from_be_bytes(packet.1[..4].try_into().unwrap());
    if id == 0 { return Err("无效的画面编号".into()); }
    packet.0 -= 2;
    packet.1.drain(..4);
    Ok((id, packet))
}

impl Lane {
    fn control(&mut self, event: &Value) -> bool {
        if matches!(event["type"].as_str(), Some("hostTiming" | "network"))
            && self.tx.max_capacity() - self.tx.capacity() >= MEDIA_DEPTH
        {
            // Reports are periodic. Keep the last slots for pause, resume and
            // format changes even when a slow player is waiting for a refresh.
            return !self.tx.is_closed();
        }
        if matches!(event["type"].as_str(), Some("video" | "pause")) {
            // Even a very short pause or format replacement invalidates
            // commands waiting behind an unrelated player or IPC write.
            self.epoch = self.epoch.wrapping_add(1);
            self.lost = None;
            self.capture = Default::default();
            #[cfg(target_os = "macos")]
            {
                self.startup = if event["type"] == "video" || event["paused"] == false {
                    DecoderStartup::WaitingForKey
                } else {
                    DecoderStartup::Idle
                };
            }
            if let Some(s) = self.session.upgrade() {
                let mut view = s.view.lock().unwrap();
                #[cfg(target_os = "macos")]
                if event["type"] == "video" || (event["paused"] == true && event["recovering"] == true) {
                    view.adapter_video_epoch = self.epoch;
                }
                if event["type"] == "pause" && event["paused"] == true {
                    s.desktop.pause(&mut view, event);
                } else if event["type"] == "video" {
                    view.ready = false;
                    view.adapter_window = None;
                    view.renew_connection();
                    s.desktop.cancel();
                }
            }
        }
        Packet::json(event).is_ok_and(|p| self.tx.try_send((self.epoch, p)).is_ok())
    }

    /// Never let a blocked decoder stall the shared adapter. Reserve slots
    /// for control packets and request a keyframe after dropping video.
    fn media(&mut self, packet: Packet) -> bool {
        // A burst of startup metadata can fill the normal media allowance.
        // Never lose the only keyframe solely because setup is still queued.
        let key = packet.0 == 1 && packet.1.first() == Some(&1);
        let queued = self.tx.max_capacity() - self.tx.capacity();
        #[cfg(target_os = "macos")]
        let startup = packet.0 == 1 && (key || self.lost.is_none())
            && self.startup.allow(key, queued, packet.1.len(), Instant::now());
        #[cfg(not(target_os = "macos"))]
        let startup = false;
        let saturated = queued >= if key || startup { KEYFRAME_DEPTH } else { MEDIA_DEPTH };
        if packet.0 == 1 {
            if saturated || (self.lost.is_some() && !key) {
                let now = Instant::now();
                if self.lost.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(500)) {
                    self.lost = Some(now);
                    return true;
                }
                return false;
            }
            self.lost = None;
        }
        if !saturated {
            let _ = self.tx.try_send((self.epoch, packet));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn power_disconnect_cannot_replace_an_approval_error_or_generic_close() {
        let code = Some("power_disconnected");
        assert_eq!(root_disconnect_code(true, "closed", code), code);
        assert_eq!(root_disconnect_code(false, "closed", code), None);
        assert_eq!(root_disconnect_code(true, "error", code), None);
        assert_eq!(root_disconnect_code(true, "closed", None), None);
        assert_eq!(root_disconnect_code(true, "error", Some("network_timeout")), None);
        assert_eq!(root_disconnect_code(false, "error", Some("network_timeout")), Some("network_timeout"));
        assert_eq!(root_disconnect_code(false, "error", Some("local_network_denied")), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_only_diagnoses_initial_lan_transport_failures_on_the_selected_endpoint() {
        let input = json!({"address":"192.168.1.7","port":45970});
        for code in ["network_timeout", "network_unreachable"] {
            let initial = root_disconnect_code(false, "error", Some(code));
            assert_eq!(failed_lan_target(&input, initial), "192.168.1.7:45970".parse().ok());
            assert_eq!(failed_lan_target(&input, root_disconnect_code(true, "error", Some(code))), None);
        }
        for code in ["connection_refused", "host_busy", "approval_timeout", "local_network_denied"] {
            assert_eq!(failed_lan_target(&input, Some(code)), None);
        }
        for address in ["127.0.0.1", "localhost", "169.254.0.2", "203.0.113.1"] {
            assert_eq!(failed_lan_target(&json!({"address":address,"port":45970}), Some("network_timeout")), None);
        }
        for port in [0, 65536] {
            assert_eq!(failed_lan_target(&json!({"address":"192.168.1.7","port":port}), Some("network_timeout")), None);
        }
    }

    #[test]
    fn only_finished_remote_app_children_close_without_retry() {
        let mut input = json!({"nativePluginId":"terndock.remote","nativeSurfaceId":"window:42"});
        let closed = json!({"type":"closed","code":"window_closed"});
        assert!(ended_app(1, &closed, &input));
        assert!(!ended_app(0, &closed, &input));
        assert!(!ended_app(1, &json!({"type":"error","code":"window_closed"}), &input));
        assert!(!ended_app(1, &json!({"type":"closed","message":"应用窗口已关闭。"}), &input));
        input["nativeSurfaceId"] = json!("display:1");
        assert!(!ended_app(1, &closed, &input));
    }

    #[test]
    fn child_media_loses_only_its_route_prefix() {
        for tag in [3, 4] {
            let (id, body) = split_media(Packet(tag, vec![0, 0, 1, 4, 1, 2, 7])).unwrap();
            assert_eq!(id, 260);
            assert_eq!(body.0, tag - 2);
            assert_eq!(body.1, vec![1, 2, 7]);
            assert!(split_media(Packet(tag, vec![0;5])).is_err());
        }
        assert_eq!(split_media(Packet(1, vec![5;16])).unwrap().0, 0);
    }

    #[test]
    fn restore_telemetry_cannot_evict_pause_or_resume() {
        let (tx, mut rx) = mpsc::channel(LANE_CAPACITY);
        let mut lane = Lane {
            tx, session: Weak::new(), epoch: 0, lost: None, ceiling: None, granted: true,
            #[cfg(target_os = "macos")]
            startup: DecoderStartup::default(),
            capture: Default::default(), exit: Exit::default(),
        };
        // No reader during restore. Fill the normal media allowance, then
        // the keyframe allowance with successive refreshes and 1 Hz stats.
        for _ in 0..4 { lane.media(Packet(1, vec![0])); }
        for _ in 0..5 {
            lane.media(Packet(1, vec![1]));
            lane.media(Packet(1, vec![1]));
            assert!(lane.control(&json!({"type":"network","rttMs":9})));
            assert!(lane.control(&json!({"type":"hostTiming","frames":[]})));
        }
        for paused in [true, false] {
            assert!(lane.control(&json!({"type":"pause","paused":paused})));
        }
        let mut signals = Vec::new();
        while let Ok((epoch, packet)) = rx.try_recv() {
            if packet.0 == 0 {
                signals.push((epoch, packet.value().unwrap()["paused"].clone()));
            }
        }
        assert_eq!(signals, [(1, json!(true)), (2, json!(false))]);
        assert!(lane.control(&json!({"type":"network","rttMs":4})));
        assert_eq!(rx.try_recv().unwrap().1.value().unwrap()["rttMs"], 4);
        drop(rx);
        assert!(!lane.control(&json!({"type":"network"})));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_decoder_startup_is_time_byte_and_depth_bounded() {
        let mut opening = DecoderStartup::WaitingForKey;
        let now = Instant::now();
        assert!(!opening.allow(false, MEDIA_DEPTH, 1, now));
        opening.allow(true, 0, 1, now);
        assert!(!opening.allow(false, KEYFRAME_DEPTH, 100, now));
        assert!(opening.allow(false, MEDIA_DEPTH, 2 * 1024 * 1024, now));
        assert!(!opening.allow(false, MEDIA_DEPTH, 1, now));
        opening.allow(true, 0, 1, now);
        assert!(!opening.allow(false, MEDIA_DEPTH, 1, now));
        opening = DecoderStartup::WaitingForKey;
        opening.allow(true, 0, 1, now);
        assert!(opening.allow(false, MEDIA_DEPTH, 100, now + Duration::from_millis(90)));
        assert!(!opening.allow(false, MEDIA_DEPTH, 100, now + Duration::from_millis(100)));
        opening.allow(true, 0, 1, now + Duration::from_millis(110));
        assert!(!opening.allow(false, MEDIA_DEPTH, 100, now + Duration::from_millis(111)));
        opening = DecoderStartup::WaitingForKey;
        opening.allow(true, KEYFRAME_DEPTH, 1, now);
        assert!(!opening.allow(false, MEDIA_DEPTH, 1, now));
        opening.allow(true, 0, 1, now);
        assert!(!opening.allow(false, 0, 1, now));
        assert!(opening.allow(false, MEDIA_DEPTH, 1, now));
        assert!(!opening.allow(false, MEDIA_DEPTH - 1, 1, now));
        assert!(!opening.allow(false, MEDIA_DEPTH, 1, now));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_cold_decoder_keeps_the_first_prediction_chain_and_reserves_pause_capacity() {
        let (tx, mut rx) = mpsc::channel(LANE_CAPACITY);
        let mut lane = Lane {
            tx, session: Weak::new(), epoch: 0, lost: None, ceiling: None, granted: true,
            #[cfg(target_os = "macos")]
            startup: DecoderStartup::default(),
            capture: Default::default(), exit: Exit::default(),
        };
        assert!(lane.control(&json!({"type":"video"})));
        assert!(!lane.media(Packet(1, vec![1])));
        // The player has taken the format and first frame. VideoToolbox can
        // spend ~70 ms opening the decoder, or nine frames at 120 Hz.
        rx.try_recv().unwrap();
        rx.try_recv().unwrap();
        for i in 1..=9 {
            if i % 2 == 0 { lane.media(Packet(2, vec![2; 128])); }
            let mut delta = vec![0; 120_000];
            delta[1] = i;
            assert!(!lane.media(Packet(1, delta)), "unneeded refresh at frame {i}");
        }
        assert!(lane.tx.capacity() >= CONTROL_RESERVE);
        assert!(lane.control(&json!({"type":"pause","paused":true})));
        let mut frames = Vec::new();
        let mut paused = false;
        while let Ok((epoch, packet)) = rx.try_recv() {
            if packet.0 == 1 { frames.push(packet.1[1]); }
            if packet.0 == 0 { paused = epoch == 2 && packet.value().unwrap()["paused"] == true; }
        }
        assert!(paused);
        assert_eq!(frames, (1..=9).collect::<Vec<_>>());
        // Pause revokes the startup allowance even before its timeout.
        for _ in 0..4 { assert!(!lane.media(Packet(1,vec![0]))); }
        assert!(lane.media(Packet(1,vec![0])));
    }

    #[test]
    fn congested_player_reserves_controls_then_recovers_only_on_keyframe() {
        let (tx, mut rx) = mpsc::channel(LANE_CAPACITY);
        let mut lane = Lane {
            tx, session: Weak::new(), epoch: 0, lost: None, ceiling: None, granted: true,
            #[cfg(target_os = "macos")]
            startup: DecoderStartup::default(),
            capture: Default::default(),
            exit: Exit::default(),
        };
        for _ in 0..4 { assert!(!lane.media(Packet(1,vec![0]))); }
        assert!(lane.media(Packet(1,vec![0])));
        while rx.try_recv().is_ok() {}
        assert!(!lane.media(Packet(1,vec![0])));
        assert!(rx.try_recv().is_err());
        assert!(!lane.media(Packet(1,vec![1])));
        assert_eq!(rx.try_recv().unwrap().1.1, vec![1]);
        assert!(lane.control(&json!({"type":"pause","paused":true})));
        assert_eq!(rx.try_recv().unwrap().0, 1);
    }
}
