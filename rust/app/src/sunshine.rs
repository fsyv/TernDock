mod configuration;
pub(crate) mod desktop;
mod folders;
mod hosts;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod player;
#[cfg(windows)]
mod usb;
mod windows;

use crate::app_lock::AppLock;
#[cfg(target_os = "macos")]
type Surface = Arc<deskferry_stream::macos::Media>;
#[cfg(windows)]
use netcatty_windows_webview::stream_surface::Surface;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, mpsc},
    thread,
};
#[cfg(windows)]
use std::{
    io::{BufRead, BufReader},
    os::windows::process::CommandExt,
    process::{Command, Stdio},
};
use tauri::{AppHandle, Emitter, EventTarget, Manager, WebviewWindow};
use uuid::Uuid;

#[derive(Default)]
pub struct Streams {
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    pairings: Mutex<HashMap<String, (Uuid, String)>>,
}

struct Session {
    id: String,
    root: String,
    host_id: String,
    app: AppHandle,
    #[cfg(windows)]
    player: player::Control,
    // The in-process Mac player also receives key releases and pointer events.
    #[cfg(target_os = "macos")]
    player: mpsc::Sender<Value>,
    view: Mutex<View>,
    placement: Mutex<()>,
    configure_gate: tokio::sync::Mutex<()>,
    desktop: desktop::Bridge,
    #[cfg(windows)]
    usb: usb::Mappings,
}

#[derive(Default)]
struct View {
    owner: String,
    detached: Option<String>,
    window_geometry: Option<windows::Geometry>,
    surface: Option<Surface>,
    layout: Option<(isize, Layout)>,
    displays: Option<Value>,
    input: Value,
    pending_config: Option<configuration::Pending>,
    ready: bool,
    generation: u64,
    desktop_generation: u64,
    connection_id: Uuid,
    stopped: bool,
}

impl View {
    fn replay_if_running(&self) -> Option<(bool, Option<Value>)> {
        (!self.stopped).then(|| (self.ready, self.displays.clone()))
    }

    fn accept_player_event(&mut self, event: &Value) -> bool {
        if self.stopped {
            return false;
        }
        match event["type"].as_str() {
            Some("ready") => {
                self.ready = true;
                self.desktop_generation = event["desktopGeneration"].as_u64().unwrap_or_default();
                self.connection_id = Uuid::new_v4();
            }
            Some("displays") => self.displays = Some(event.clone()),
            Some(kind @ ("error" | "reconnecting")) => {
                self.ready = false;
                self.displays = None;
                self.generation = self.generation.wrapping_add(1);
                // A retry may reach start() before the old child has exited.
                self.stopped = kind == "error";
            }
            Some(
                "patch" | "release" | "stats" | "status"
                | "focus" | "desktopPreempt",
            ) => {}
            _ => return false,
        }
        true
    }
}

#[derive(Clone, Default, Deserialize)]
#[serde(default)]
struct Rect {
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    radius: i32,
}

impl Rect {
    // Match the native mask format on both platforms, in physical pixels.
    fn cutout(&self) -> [i32; 5] {
        let [x, y, w, h] = self.bounds();
        [x, y, w, h, self.radius.clamp(0, w.min(h).max(0) / 2)]
    }

    fn bounds(&self) -> [i32; 4] {
        [self.x, self.y, self.width, self.height].map(|v| v.clamp(-100_000, 100_000))
    }
}

#[derive(Clone, Deserialize)]
struct Layout {
    #[serde(flatten)]
    rect: Rect,
    visible: bool,
    focused: bool,
    #[serde(default)]
    cutouts: Vec<Rect>,
}

fn window_id(window: &WebviewWindow) -> Result<isize, String> {
    #[cfg(windows)]
    let id = window.hwnd().map_err(error)?.0 as isize;
    #[cfg(target_os = "macos")]
    let id = window.ns_window().map_err(error)? as isize;
    Ok(id)
}

fn error(err: impl std::fmt::Display) -> String {
    err.to_string()
}

fn field<'a>(input: &'a Value, key: &str) -> Result<&'a str, String> {
    input[key]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or_else(|| format!("缺少 Sunshine 参数 {key}"))
}

impl Session {
    fn emit(&self, event: Value) {
        let _ = self.emit_checked(event);
    }

    fn emit_checked(&self, mut event: Value) -> Result<(), String> {
        event["sessionId"] = json!(self.id);
        event["hostId"] = json!(self.host_id);
        let owner = self.view.lock().unwrap().owner.clone();
        let popup = if owner != self.root {
            self.app.emit_to(
                EventTarget::webview_window(&owner),
                "terndock:sunshine",
                &event,
            )
        } else {
            Ok(())
        };
        let root = self.app.emit_to(
            EventTarget::webview_window(&self.root),
            "terndock:sunshine",
            event,
        );
        root.and(popup).map_err(error)
    }

    fn send(&self, command: Value) -> Result<(), String> {
        #[cfg(target_os = "macos")]
        return self
            .player
            .send(command)
            .map_err(|_| "串流进程已结束，请重新连接".into());
        #[cfg(windows)]
        self.player.send(command)
    }

    fn place(&self) -> Result<(), String> {
        let _guard = self.placement.lock().unwrap();
        let (surface, layout, stopped) = {
            let view = self.view.lock().unwrap();
            (view.surface.clone(), view.layout.clone(), view.stopped)
        };
        let Some(surface) = surface else {
            return Ok(());
        };
        if stopped || layout.is_none() {
            surface.hide();
            return Ok(());
        }
        let (parent, layout) = layout.unwrap();
        let holes: Vec<_> = layout.cutouts.iter().take(128).map(Rect::cutout).collect();
        #[cfg(target_os = "macos")]
        if layout.visible {
            let view = self.view.lock().unwrap();
            surface.place(
                parent,
                layout.rect.bounds(),
                &holes,
                view.input["config"]["scaling"].as_str().unwrap_or("fit"),
            );
        } else {
            surface.hide();
        }
        #[cfg(windows)]
        surface
            .place(parent, layout.rect.bounds(), &holes, layout.visible)
            .map_err(error)?;
        self.send(json!({"type":"focus","active":layout.visible && layout.focused,"visible":layout.visible}))
    }

    fn stop(&self) {
        let mut view = self.view.lock().unwrap();
        view.ready = false;
        view.stopped = true;
        view.pending_config.take();
        if let Some(surface) = &view.surface {
            surface.hide();
        }
        drop(view);
        self.desktop.cancel();
        #[cfg(windows)]
        self.usb.stop_all();
        #[cfg(windows)]
        self.player.stop();
        #[cfg(target_os = "macos")]
        let _ = self.player.send(json!({"type":"stop"}));
    }

    #[cfg(windows)]
    fn attach_surface(&self, event: &Value, pid: u32) -> Result<(), String> {
        if self.view.lock().unwrap().stopped {
            return Ok(());
        }
        let hwnd = event["hwnd"].as_i64().ok_or("无效的串流窗口")?;
        let surface = Surface::new(hwnd as isize, pid).map_err(error)?;
        self.view.lock().unwrap().surface = Some(surface);
        self.place()
    }

    fn handle_output(self: &Arc<Self>, event: Value, _pid: u32) {
        #[cfg(windows)]
        let mut event = event;
        if event["type"] == "configReply" {
            configuration::resolve(self, event);
            return;
        }
        if event["type"] == "desktopReply" {
            self.desktop.resolve(event);
            return;
        }
        #[cfg(windows)]
        if event["type"] == "window" {
            let Err(err) = self.attach_surface(&event, _pid) else {
                return;
            };
            event = json!({"type":"error","message":err});
        }
        if !self.view.lock().unwrap().accept_player_event(&event) {
            return;
        }
        if matches!(
            event["type"].as_str(),
            Some("reconnecting" | "error" | "desktopPreempt")
        ) {
            self.desktop.cancel();
        }
        if event["type"] == "error" {
            self.stop();
            // A concurrent start may have already replaced this player.
            let state = self.app.state::<Streams>();
            let sessions = state.sessions.lock().unwrap();
            if sessions.get(&self.id).is_some_and(|s| Arc::ptr_eq(self, s)) {
                self.emit(event);
            }
            return;
        }
        #[cfg(windows)]
        if event["type"] == "reconnecting" {
            self.usb.stop_all();
        }
        self.emit(event);
    }

    #[cfg(windows)]
    fn supervise(
        self: &Arc<Self>,
        rx: mpsc::Receiver<Value>,
        peers: Vec<Value>,
    ) -> Result<(), String> {
        let input = self.view.lock().unwrap().input.clone();
        let prepared = hosts::prepare(&self.app, &input, &peers)?;
        // Only the Windows player's private stdin receives the encrypted identity.
        let mut request = json!({
            "type":"start", "address":prepared.address, "appId":prepared.app_id,
            "application":input.get("appId").is_some(),
            "config":input["config"], "pairing":prepared.encrypted,
        });
        request["monitorCenter"] = input["monitorCenter"].clone();
        if self.view.lock().unwrap().stopped {
            return Ok(());
        }
        let exe = self
            .app
            .path()
            .resource_dir()
            .map_err(error)?
            .join("sunshine")
            .join("terndock-stream.exe");
        let mut child = Command::new(&exe)
            .current_dir(exe.parent().ok_or("无效的播放器路径")?)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|err| format!("无法启动串流组件，请检查安装。{err}"))?;
        let pid = child.id();
        let output = BufReader::new(child.stdout.take().unwrap());
        let session = self.clone();
        let reader = thread::spawn(move || {
            for line in output.lines().map_while(Result::ok) {
                if let Ok(event) = serde_json::from_str::<Value>(&line) {
                    session.handle_output(event, pid);
                }
            }
        });
        self.player.supervise(child, request, rx);
        let _ = reader.join();
        if !self.view.lock().unwrap().stopped {
            return Err("串流已结束，请重新连接。".into());
        }
        Ok(())
    }

    fn start(window: &WebviewWindow, mut input: Value) -> Result<(), String> {
        let parent = window_id(window)?;
        let size = window.inner_size().map_err(error)?;
        input["monitorCenter"] = window
            .current_monitor()
            .ok()
            .flatten()
            .map(|monitor| {
                let p = monitor.position();
                let s = monitor.size();
                json!([p.x + (s.width / 2) as i32, p.y + (s.height / 2) as i32])
            })
            .unwrap_or(Value::Null);
        let id = field(&input, "sessionId")?.to_owned();
        let host_id = field(&input, "hostId")?.to_owned();
        let streams = window.state::<Streams>();
        let mut sessions = streams.sessions.lock().unwrap();
        let mut root = window.label().to_owned();
        let mut detached = None;
        let mut layout = Some((
            parent,
            Layout {
                rect: Rect {
                    x: 0,
                    y: 0,
                    width: size.width as i32,
                    height: size.height as i32,
                    radius: 0,
                },
                visible: false,
                focused: false,
                cutouts: Vec::new(),
            },
        ));
        if let Some(session) = sessions.get(&id).cloned() {
            let view = session.view.lock().unwrap();
            if session.host_id != host_id
                || (view.owner != window.label() && session.root != window.label())
            {
                return Err("串流会话与主机不匹配".into());
            }
            if let Some((ready, displays)) = view.replay_if_running() {
                drop(view);
                drop(sessions);
                if let Some(displays) = displays {
                    session.emit(displays);
                }
                if ready {
                    session.emit(json!({"type":"ready"}));
                }
                return Ok(());
            }
            if view.owner != window.label() {
                return Err("请返回独立窗口重连".into());
            }
            root = session.root.clone();
            detached = view.detached.clone();
            layout = view.layout.clone();
        } else if window.label().starts_with("sunshine-") {
            return Err("原会话已关闭".into());
        }
        // Take the snapshot under the insertion lock, then do the network
        // checks on the new worker. Two concurrent opens cannot both go first.
        let mut peers = Vec::new();
        for other in sessions.values().filter(|s| s.id != id) {
            let view = other.view.lock().unwrap();
            if view.stopped {
                continue;
            }
            if other.host_id == host_id {
                return Err("此主机已在另一个窗口中连接".into());
            }
            if hosts::same_machine(&input, &view.input) {
                if input["port"] == view.input["port"] {
                    return Err("该 Sunshine 端口已在串流，请使用独立的扩展屏端口。".into());
                }
                peers.push(view.input.clone());
            }
        }
        #[cfg(windows)]
        let (player, receiver) = player::Control::new();
        #[cfg(target_os = "macos")]
        let (player, receiver) = mpsc::channel();
        let session = Arc::new(Session {
            app: window.app_handle().clone(),
            id: id.clone(),
            root: root.clone(),
            host_id,
            player,
            #[cfg(windows)]
            usb: Default::default(),
            desktop: Default::default(),
            placement: Mutex::new(()),
            configure_gate: tokio::sync::Mutex::new(()),
            view: Mutex::new(View {
                owner: window.label().to_owned(),
                detached,
                layout,
                input,
                ..View::default()
            }),
        });
        sessions.insert(id.clone(), session.clone());
        thread::spawn(move || {
            let result = session.supervise(receiver, peers);
            session.view.lock().unwrap().ready = false;
            session.desktop.cancel();
            #[cfg(windows)]
            session.usb.stop_all();
            let state = session.app.state::<Streams>();
            let mut sessions = state.sessions.lock().unwrap();
            if sessions
                .get(&id)
                .is_some_and(|other| Arc::ptr_eq(&session, other))
            {
                let mut view = session.view.lock().unwrap();
                view.ready = false;
                view.stopped = true;
                view.pending_config.take();
                view.surface = None;
                drop(view);
                if let Err(err) = result {
                    session.emit(json!({"type":"error","message":err}));
                }
                if session.view.lock().unwrap().detached.is_none() {
                    sessions.remove(&id);
                }
            }
        });
        Ok(())
    }
}

pub fn close_owner(app: &AppHandle, label: &str) {
    let Some(state) = app.try_state::<Streams>() else {
        return;
    };
    state
        .pairings
        .lock()
        .unwrap()
        .retain(|_, (_, owner)| owner != label);
    let mut sessions = state.sessions.lock().unwrap();
    let mut popups = Vec::new();
    sessions.retain(|_, session| {
        let view = session.view.lock().unwrap();
        let owns = session.root == label || view.owner == label;
        if session.root == label {
            popups.extend(view.detached.clone());
        }
        drop(view);
        if owns {
            session.stop();
            if session.root != label {
                session.emit(json!({"type":"closed"}));
            }
        }
        !owns
    });
    drop(sessions);
    for popup in popups {
        if let Some(window) = app.get_webview_window(&popup) {
            let _ = window.destroy();
        }
    }
}

pub fn shutdown(app: &AppHandle) {
    let state = app.state::<Streams>();
    state.pairings.lock().unwrap().clear();
    let sessions = std::mem::take(&mut *state.sessions.lock().unwrap());
    for session in sessions.into_values() {
        session.stop();
        session.emit(json!({"type":"closed"}));
        let popup = session.view.lock().unwrap().detached.clone();
        if let Some(label) = popup
            && let Some(window) = app.get_webview_window(&label)
        {
            let _ = window.destroy();
        }
    }
}

#[tauri::command]
pub async fn sunshine(
    window: WebviewWindow,
    action: String,
    input: Value,
) -> Result<Value, String> {
    let label = window.label();
    if label != "main" && !label.starts_with("session-window-") && !label.starts_with("sunshine-") {
        return Err("此窗口不能管理 Sunshine 会话".into());
    }
    window.state::<AppLock>().require_unlocked()?;
    let app = window.app_handle().clone();
    match action.as_str() {
        "applications" | "appPoster" | "quitApplication" => {
            return tauri::async_runtime::spawn_blocking(move || {
                hosts::applications(&app, &action, &input)
            })
            .await
            .map_err(error)?;
        }
        "pin" => return Ok(json!(deskferry_sunshine::generate_pin())),
        "pair" | "cancelPair" | "forget" | "hasPairing" | "discover" | "probe" | "openPairPage" => {
            return tauri::async_runtime::spawn_blocking(move || match action.as_str() {
                "hasPairing" => Ok(json!(
                    hosts::directory(&app, field(&input, "hostId")?)?
                        .join(hosts::PAIR_FILE)
                        .is_file()
                )),
                "discover" => hosts::discover(),
                "probe" => hosts::probe(&app, &input),
                "openPairPage" => {
                    let page = deskferry_sunshine::pairing_page(&hosts::endpoint(&input)?)
                        .map_err(error)?;
                    open::that(page.as_str()).map_err(error)?;
                    Ok(Value::Null)
                }
                _ => hosts::pairing(&app, window.label(), &action, &input),
            })
            .await
            .map_err(error)?;
        }
        "start" => {
            Session::start(&window, input)?;
            return Ok(Value::Null);
        }
        "fullscreen" => {
            window
                .set_fullscreen(input["enabled"] == true)
                .map_err(error)?;
            return Ok(Value::Null);
        }
        "popup" => return windows::claim(&window),
        _ => {}
    }
    let state = app.state::<Streams>();
    let id = field(&input, "sessionId")?;
    let session = state.sessions.lock().unwrap().get(id).cloned();
    let Some(session) = session else {
        return match action.as_str() {
            "layout" | "stop" | "sync" | "release" => Ok(Value::Null),
            _ => Err("串流会话已断开".into()),
        };
    };
    let owner = session.view.lock().unwrap().owner.clone();
    if window.label() != owner && window.label() != session.root {
        return Err("无法访问其他窗口的串流".into());
    }
    if matches!(
        action.as_str(),
        "usbStatus"
            | "usbConnect"
            | "usbDisconnect"
            | "folderList"
            | "folderDownload"
            | "folderCancel"
            | "displays"
            | "displayScale"
    ) {
        let view = session.view.lock().unwrap();
        if window.label() != view.owner || !view.ready || view.stopped {
            return Err("请在已连接的 Sunshine 窗口中操作".into());
        }
    }
    match action.as_str() {
        "desktopRequest" => return desktop::request(&session, window.label(), &input).await,
        "folderList" | "folderDownload" | "folderCancel" => {
            return folders::handle(window, session, action, input).await;
        }
        #[cfg(target_os = "macos")]
        "usbStatus" | "usbConnect" | "usbDisconnect" => {
            return Err("USB 映射需要 Windows 的 usbipd-win。".into());
        }
        #[cfg(target_os = "macos")]
        "manualInput" => {
            let view = session.view.lock().unwrap();
            if view.owner != window.label()
                || !view.ready
                || view.stopped
                || view.input["config"]["viewOnly"] != false
            {
                return Err("此窗口无法控制当前桌面。".into());
            }
            session.send(json!({"type":"manualInput", "event":input["event"],"desktopGeneration":view.desktop_generation}))?;
        }
        #[cfg(windows)]
        "usbStatus" | "usbConnect" | "usbDisconnect" => {
            return usb::request(&session, &action, &input).await;
        }
        "displays" | "displayScale" => {
            let owner = window.label().to_owned();
            return tauri::async_runtime::spawn_blocking(move || {
                hosts::display_request(&session, &owner, &action, &input)
            })
            .await
            .map_err(error)?;
        }
        "stop" => {
            // A failed player can be replaced under the same tab ID between
            // the owner check above and this command acquiring the lock.
            let mut sessions = state.sessions.lock().unwrap();
            if !sessions
                .get(id)
                .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                return Ok(Value::Null);
            }
            sessions.remove(id);
            drop(sessions);
            session.stop();
            session.emit(json!({"type":"closed"}));
            let popup = session.view.lock().unwrap().detached.clone();
            if let Some(popup) = popup
                && let Some(peer) = app.get_webview_window(&popup)
            {
                let _ = peer.destroy();
            }
        }
        "detach" => windows::detach(&window, session)?,
        "reattach" => windows::reattach(&window, &session)?,
        "activate" => {
            if let Some(target) = app.get_webview_window(&owner) {
                target.unminimize().map_err(error)?;
                target.set_focus().map_err(error)?;
            }
        }
        "layout" => {
            let layout: Layout = serde_json::from_value(input["layout"].clone()).map_err(error)?;
            let parent = window_id(&window)?;
            {
                let mut view = session.view.lock().unwrap();
                if view.owner != window.label() {
                    return Ok(Value::Null);
                }
                view.layout = Some((parent, layout));
            }
            tauri::async_runtime::spawn_blocking(move || session.place())
                .await
                .map_err(error)??;
        }
        "sync" | "configure" => {
            configuration::apply(&session, &window, action == "configure", input).await?;
        }
        "rebuildDesktop" => {
            let view = session.view.lock().unwrap();
            if view.owner != window.label()
                || !view.ready
                || view.stopped
                || view.input["config"]["viewOnly"] != false
                || view.input.get("appId").is_some()
            {
                return Err("当前不是活动桌面串流。".into());
            }
            let generation = view.desktop_generation;
            drop(view);
            session.send(json!({"type":action, "generation":generation}))?;
        }
        "reconnect" | "screenshot" | "release" | "paste" | "ctrlAltDel" => {
            session.send(json!({"type":action}))?;
        }
        _ => return Err("未知的串流操作".into()),
    }
    Ok(Value::Null)
}

#[cfg(test)]
mod tests {
    use super::{View, json};

    #[test]
    fn terminal_error_prevents_reuse_before_child_exit() {
        let mut view = View::default();
        assert!(view.accept_player_event(&json!({"type":"ready"})));
        assert!(view.accept_player_event(&json!({"type":"displays","displays":[]})));
        assert!(view.accept_player_event(&json!({"type":"error","message":"offline"})));

        // Retry immediately, without waiting for the supervisor to reap the child.
        assert!(view.replay_if_running().is_none());
        assert!(!view.ready);
        assert_eq!(view.generation, 1);
        for kind in ["ready", "reconnecting", "error"] {
            assert!(!view.accept_player_event(&json!({"type":kind})));
        }
        assert!(view.replay_if_running().is_none());
        assert_eq!(view.generation, 1);
    }

    #[test]
    fn transient_reconnect_reuses_player_and_accepts_next_ready() {
        let mut view = View::default();
        assert!(view.accept_player_event(&json!({"type":"ready"})));
        assert!(
            view.accept_player_event(&json!({"type":"displays","displays":[{"id":"previous"}]}))
        );
        assert!(view.accept_player_event(&json!({"type":"reconnecting"})));
        assert_eq!(view.replay_if_running(), Some((false, None)));
        assert_eq!(view.generation, 1);
        assert!(view.accept_player_event(&json!({"type":"ready"})));
        assert_eq!(view.replay_if_running(), Some((true, None)));
    }
}
