use super::{Session, Streams, error, hosts};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tauri::{Manager, Monitor, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent};
use uuid::Uuid;

// Serde also accepts the four-element array written by earlier versions.
#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
pub(super) struct Geometry {
    x: i32,
    y: i32,
    width: u32,
    height: u32,
    #[serde(default)]
    maximized: bool,
    #[serde(default)]
    scale: Option<f64>,
    // An automatically fitted viewport is not a user-selected pixel limit.
    #[serde(default)]
    manual_size: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchor: Option<AppAnchor>,
}

// Keep an app aligned to the same edge when the local display is rearranged
// or its scale changes. Never store a window title or a document name.
#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
struct AppAnchor {
    monitor: u64,
    x: f64,
    y: f64,
}

fn monitor_id(monitor: &Monitor) -> Option<u64> {
    let name = monitor.name()?.trim();
    if name.is_empty() { return None; }
    let hash = ring::digest::digest(&ring::digest::SHA256, name.as_bytes());
    Some(u64::from_be_bytes(hash.as_ref()[..8].try_into().ok()?))
}

impl AppAnchor {
    fn capture(bounds: Geometry, monitor: u64, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> Self {
        let fraction = |pos: i32, start: i32, travel: u32| {
            if travel == 0 { return 0.5; }
            ((f64::from(pos) - f64::from(start)) / f64::from(travel)).clamp(0., 1.)
        };
        Self {
            monitor,
            x: fraction(bounds.x, origin.x, size.width.saturating_sub(bounds.width)),
            y: fraction(bounds.y, origin.y, size.height.saturating_sub(bounds.height)),
        }
    }

    fn restore(self, bounds: &mut Geometry, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>) {
        let offset = |travel: u32, fraction: f64| (f64::from(travel) * fraction.clamp(0., 1.)).round() as i32;
        bounds.x = origin.x.saturating_add(offset(size.width.saturating_sub(bounds.width), self.x));
        bounds.y = origin.y.saturating_add(offset(size.height.saturating_sub(bounds.height), self.y));
    }
}

// Automatic fitting must not become the next launch's size preference.
// Otherwise alternating wide and tall source windows shrink on every launch.
#[derive(Clone, Copy)]
pub(super) struct AppPlacement {
    preferred: Geometry,
    shown: Geometry,
}

impl AppPlacement {
    fn remember(self, mut current: Geometry) -> Geometry {
        let (Some(from), Some(to)) = (self.shown.scale, current.scale) else { return current };
        if from > 0.0 && to > 0.0 {
            let scaled = |value: u32| (f64::from(value) * to / from).round() as u32;
            if current.width.abs_diff(scaled(self.shown.width)) <= 2
                && current.height.abs_diff(scaled(self.shown.height)) <= 2
            {
                // An automatic fallback on a laptop should not erase the
                // external display preference unless the user moved the app.
                if self.preferred.anchor.is_some()
                    && self.preferred.anchor.map(|a| a.monitor) != self.shown.anchor.map(|a| a.monitor)
                    && current.x.abs_diff(self.shown.x) <= 2
                    && current.y.abs_diff(self.shown.y) <= 2
                    && current.maximized == self.shown.maximized
                {
                    return self.preferred;
                }
                current.width = scaled(self.preferred.width);
                current.height = scaled(self.preferred.height);
                current.manual_size = self.preferred.manual_size;
            } else {
                current.manual_size = true;
            }
        }
        current
    }
}

impl Geometry {
    fn saved_scale(&self) -> Option<f64> {
        self.scale.filter(|s| (0.5..=10.0).contains(s))
    }

    // A window can straddle monitors or have its title bar just outside the
    // work area. A single point would pick the wrong monitor in both cases.
    fn overlap(&self, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>, scale: f64) -> u64 {
        // On macOS each monitor multiplies its global point coordinates by
        // its own backing scale. Compare all work areas in the saved window's
        // pixel grid. Legacy records without a scale retain their raw bounds.
        let (origin, size) = match self.saved_scale() {
            Some(old) if cfg!(target_os = "macos") => (
                origin.to_logical::<f64>(scale).to_physical::<i32>(old),
                size.to_logical::<f64>(scale).to_physical::<u32>(old),
            ),
            _ => (origin, size),
        };
        let extent = |a: i32, w: u32, b: i32, v: u32| {
            let start = i64::from(a.max(b));
            let end = (i64::from(a) + i64::from(w)).min(i64::from(b) + i64::from(v));
            (end - start).max(0) as u64
        };
        extent(self.x, self.width, origin.x, size.width)
            * extent(self.y, self.height, origin.y, size.height)
    }

    fn rescale(&mut self, scale: f64) {
        if let Some(old) = self.saved_scale() {
            if cfg!(target_os = "macos") {
                self.x = (f64::from(self.x) * scale / old).round() as i32;
                self.y = (f64::from(self.y) * scale / old).round() as i32;
            }
            self.width = (f64::from(self.width) * scale / old).round() as u32;
            self.height = (f64::from(self.height) * scale / old).round() as u32;
        }
        self.scale = Some(scale);
    }

    // Only choose a viewport on open. Logical window size belongs to the
    // application, while codec changes and popups belong to the renderer.
    fn fit_app(&mut self, source: (u32, u32, Option<u32>), area: PhysicalSize<u32>, scale: f64) {
        if self.manual_size || self.maximized { return; }
        let (width, height, dpi) = source;
        let (w, h) = (f64::from(width), f64::from(height));
        if w < 1. || h < 1. { return; }
        let native = dpi.map_or(1., |d| scale * 96. / f64::from(d));
        let factor = native
            .max(480.0 * scale / w).max(300.0 * scale / h)
            .min(0.75 * f64::from(area.width) / w)
            .min(0.75 * f64::from(area.height) / h);
        self.width = (w * factor).round() as u32;
        self.height = (h * factor).round() as u32;
    }

    fn fit(&mut self, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>, scale: f64) {
        self.width = self
            .width
            .max((480.0 * scale).round() as u32)
            .min(size.width);
        self.height = self
            .height
            .max((300.0 * scale).round() as u32)
            .min(size.height);
        self.x = self
            .x
            .clamp(origin.x, origin.x + (size.width - self.width) as i32);
        self.y = self
            .y
            .clamp(origin.y, origin.y + (size.height - self.height) as i32);
    }
}

// AppKit positions the window in points. Passing physical values would
// make Tao convert them using the popup's current screen, before it moves.
fn popup_position(position: PhysicalPosition<i32>, scale: f64) -> tauri::Position {
    if cfg!(target_os = "macos") {
        position.to_logical::<f64>(scale).into()
    } else {
        position.into()
    }
}

fn popup_size(size: PhysicalSize<u32>, scale: f64) -> tauri::Size {
    if cfg!(target_os = "macos") {
        size.to_logical::<f64>(scale).into()
    } else {
        size.into()
    }
}

// A saved window position belongs to one verified machine and one application.
// Window handles, document names and command lines are deliberately not keys.
pub(super) fn geometry_scope(parent: &super::View, surface: &str) -> Option<String> {
    let peer = parent.adapter_grant.as_ref()?["peerId"].as_str()?;
    if peer.len() != 64 || !peer.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let rows = parent.adapter_surfaces.as_ref()?["surfaces"].as_array()?;
    let mut id = surface;
    for _ in 0..rows.len() {
        let target = rows.iter().find(|row| row["id"] == id)?;
        match target["kind"].as_str()? {
            "window" => id = target["parentId"].as_str()?,
            "app" | "display" => return Some(format!("{}\0{}\0{}\0{}", parent.input["nativePluginId"], parent.input["port"], peer, id)),
            _ => return None,
        }
    }
    None
}

fn geometry_name(view: &super::View) -> Option<String> {
    if view.input["nativeSurfaceId"].is_string() {
        // Surface names come from another machine. Never use one as a file path.
        let scope = format!("{}\0{}", view.geometry_scope.as_ref()?, view.geometry_slot);
        let hash = ring::digest::digest(&ring::digest::SHA256, scope.as_bytes());
        let key = u128::from_be_bytes(hash.as_ref()[..16].try_into().unwrap());
        return Some(format!("surface-{key:032x}-window.json"));
    }
    Some(match view.input["appId"].as_u64() {
        Some(id) => format!("app-{id}-window.json"),
        None => "window.json".into(),
    })
}

fn saved_geometry(session: &Session) -> Option<Geometry> {
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join(geometry_name(&session.view.lock().unwrap())?);
    serde_json::from_slice(&fs::read(path).ok()?).ok()
}

fn position_popup(owner: &WebviewWindow, window: &WebviewWindow, session: &Session, remember: bool) -> Option<()> {
    let (slot, frame) = {
        let view = session.view.lock().unwrap();
        let frame = view.input["nativeSurfaceId"].as_str()
            .filter(|id| !id.starts_with("display:"))
            .map(|_| {
                let state = view.adapter_window.as_ref().map(|e| &e["windowState"])
                    .filter(|w| w["minimized"] == false && w["popup"] == false);
                let source = state.or(view.adapter_video.as_ref());
                // Fall back to a logical default if detach precedes the first picture.
                source.and_then(|v| Some((u32::try_from(v["width"].as_u64()?).ok()?,
                    u32::try_from(v["height"].as_u64()?).ok()?,
                    state.and_then(|w| w["dpi"].as_u64()).filter(|d| (48..=960).contains(d)).map(|d| d as u32))))
                    .unwrap_or((1280, 720, Some(96)))
            });
        (view.geometry_slot, frame)
    };
    let previous = if remember { saved_geometry(session) } else { None };
    let anchor = previous.and_then(|saved| saved.anchor).filter(|_| frame.is_some());
    let target = previous.and_then(|saved| {
        window.available_monitors().ok()?.into_iter().filter_map(|monitor| {
            let area = monitor.work_area();
            if area.size.width == 0 || area.size.height == 0 { return None; }
            let overlap = saved.overlap(area.position, area.size, monitor.scale_factor());
            // Some systems report the same name for two displays. Prefer the
            // one that overlaps the old position among matching names.
            let matches = anchor.map_or(overlap > 0, |a| monitor_id(&monitor) == Some(a.monitor));
            matches.then_some((overlap, monitor))
        }).max_by_key(|(overlap, _)| *overlap)
    });
    let center = target.is_none();
    let monitor = target.map(|(_, monitor)| monitor)
        .or_else(|| owner.current_monitor().ok().flatten())
        .filter(|m| m.work_area().size.width > 0 && m.work_area().size.height > 0)
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    if area.size.width == 0 || area.size.height == 0 { return None; }
    let scale = monitor.scale_factor();
    let mut saved = previous.unwrap_or(Geometry {
        x: 0, y: 0, width: 1280, height: 720, maximized: false, scale: Some(1.0), manual_size: false,
        anchor: None,
    });
    saved.rescale(scale);
    let preferred = saved;
    if frame.is_some() && center {
        // Do not maximize over the user's current screen after undocking.
        saved.maximized = false;
    }
    if let Some(frame) = frame {
        saved.fit_app(frame, area.size, scale);
        // A manual size may be larger than the remaining display. Keep its
        // original preference so docking again does not permanently shrink it.
        if center && saved.manual_size
            && (saved.width >= area.size.width || saved.height >= area.size.height)
        {
            let factor = 0.75 * (f64::from(area.size.width) / f64::from(saved.width))
                .min(f64::from(area.size.height) / f64::from(saved.height));
            saved.width = (f64::from(saved.width) * factor).round() as u32;
            saved.height = (f64::from(saved.height) * factor).round() as u32;
        }
    }
    saved.fit(area.position, area.size, scale);
    if center {
        // Open new sessions on the invoking display, also after undocking.
        let shift = if slot == 0 { 0 } else { ((slot % 6 + 1) as f64 * 20.0 * scale) as i32 };
        saved.x = area.position.x + ((area.size.width - saved.width) / 2) as i32 + shift;
        saved.y = area.position.y + ((area.size.height - saved.height) / 2) as i32 + shift;
        saved.fit(area.position, area.size, scale);
    } else if let Some(anchor) = anchor {
        anchor.restore(&mut saved, area.position, area.size);
    }
    if frame.is_some() {
        saved.anchor = monitor_id(&monitor).map(|id| AppAnchor::capture(saved, id, area.position, area.size));
    }
    // Let Windows process the move to the target DPI before applying the
    // physical client size, otherwise WM_DPICHANGED rescales it a second time.
    #[cfg(not(target_os = "macos"))]
    window.set_position(area.position).ok()?;
    if (frame.is_some() || cfg!(target_os = "macos")) && (f64::from(area.size.width) < 480.0 * scale
        || f64::from(area.size.height) < 300.0 * scale)
    {
        let minimum = PhysicalSize::new(
            area.size.width.min((480.0 * scale).round() as u32),
            area.size.height.min((300.0 * scale).round() as u32),
        );
        let _ = window.set_min_size(Some(popup_size(minimum, scale)));
    }
    window
        .set_size(popup_size(PhysicalSize::new(saved.width, saved.height), scale))
        .ok()?;
    window
        .set_position(popup_position(PhysicalPosition::new(saved.x, saved.y), scale))
        .ok()?;
    {
        let mut view = session.view.lock().unwrap();
        view.window_geometry = Some(saved);
        view.app_placement = frame.map(|_| AppPlacement { preferred, shown: saved });
    }
    if saved.maximized {
        window.maximize().ok()?;
    }
    Some(())
}

fn track_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    if window.is_fullscreen().ok()? || window.is_minimized().ok()? {
        return Some(());
    }
    let is_app = session.view.lock().unwrap().app_placement.is_some();
    let monitor = if is_app { window.current_monitor().ok().flatten() } else { None };
    if window.is_maximized().ok()? {
        let mut view = session.view.lock().unwrap();
        let bounds = view.window_geometry.as_mut()?;
        bounds.maximized = true;
        if let (Some(anchor), Some(id)) = (&mut bounds.anchor, monitor.as_ref().and_then(monitor_id)) {
            anchor.monitor = id;
        }
        return Some(());
    }
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    if size.width == 0 || size.height == 0 {
        return Some(());
    }
    let scale = monitor.as_ref().map(Monitor::scale_factor).or_else(|| window.scale_factor().ok());
    let mut bounds = Geometry {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized: false,
        manual_size: false,
        scale,
        anchor: None,
    };
    bounds.anchor = monitor.as_ref().and_then(|m| {
        let area = m.work_area();
        Some(AppAnchor::capture(bounds, monitor_id(m)?, area.position, area.size))
    });
    session.view.lock().unwrap().window_geometry = Some(bounds);
    Some(())
}

fn save_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    track_geometry(window, session);
    write_geometry(session, false)
}

// Programmatic destroy skips CloseRequested. Use the last normal bounds
// captured by the popup, even if the OS has already destroyed its handle.
pub(super) fn remember_closed_app(session: &Session) {
    let _ = write_geometry(session, true);
}

fn write_geometry(session: &Session, closed_app: bool) -> Option<()> {
    let (name, geometry) = {
        let view = session.view.lock().unwrap();
        if view.input["preferences"]["rememberWindow"] != true
            || (closed_app && (view.app_placement.is_none()
                || view.detached.as_deref() != Some(view.owner.as_str())))
        {
            return None;
        }
        let current = view.window_geometry?;
        (geometry_name(&view)?, view.app_placement.map_or(current, |placement| placement.remember(current)))
    };
    let path = hosts::directory(&session.app, &session.host_id).ok()?.join(name);
    hosts::write(&path, &serde_json::to_vec(&geometry).ok()?).ok()
}

// Never look up a launcher by title or address. A replacement with the
// same session ID may already belong to another connection.
#[cfg(target_os = "macos")]
pub(super) fn order_launcher(session: &Session, closing: &WebviewWindow) -> Option<()> {
    let (parent_id, link) = {
        let view = session.view.lock().ok()?;
        if !super::native::game_window(&view.input) { return None; }
        (view.input["nativeParentSessionId"].as_str()?.to_owned(), view.adapter_link.clone()?)
    };
    let streams = session.app.state::<Streams>();
    let parent = streams.sessions.lock().ok()?.get(&parent_id)?.clone();
    if session.host_id != parent.host_id || session.root != parent.root { return None; }
    let label = {
        let view = parent.view.lock().ok()?;
        if view.stopped || !view.ready || !link.shares_connection(view.adapter_link.as_ref()?)
            || view.adapter_pause.as_ref().is_some_and(|e| e["paused"] == true) {
            return None;
        }
        view.detached.clone()?
    };
    let source = session.app.get_webview_window(&label)?;
    let game = closing.clone();
    closing.run_on_main_thread(move || {
        if let (Ok(game), Ok(source)) = (super::window_id(&game), super::window_id(&source)) {
            deskferry_stream::macos::order_launcher(game, source);
        }
    }).ok()
}

#[cfg(target_os = "macos")]
fn sync_window_menu(window: &WebviewWindow, opening: bool) {
    let popup = window.clone();
    let _ = window.run_on_main_thread(move || {
        if let Ok(parent) = super::window_id(&popup) {
            deskferry_stream::macos::player_window_menu(parent, opening);
        }
    });
}

// Snapshot under the lock and perform native operations only after releasing it.
// Use catalog identities for titles, never the most recent foreground window.
pub(super) fn refresh_application(session: &Session) {
    use base64::{Engine,engine::general_purpose::STANDARD};
    let snapshot = (|| {
        let view=session.view.lock().unwrap();
        let label=view.detached.clone()?;
        let surface=view.input["nativeSurfaceId"].as_str()?;
        if surface.starts_with("display:") || view.stopped {return None}
        let rows=view.adapter_surfaces.as_ref()?["surfaces"].as_array()?;
        let bound=view.adapter_video.as_ref().and_then(|v|v["boundWindow"].as_str());
        let mut item=rows.iter().find(|s|s["id"]==surface)?;
        if item["kind"]=="app" && let Some(win)=rows.iter().find(|s|
            s["parentId"]==surface && s["id"].as_str()==bound) {item=win}
        let title=item["title"].as_str()?.to_owned();
        for _ in 0..rows.len(){
            if item["kind"]=="app" {break}
            item=rows.iter().find(|s|s["id"]==item["parentId"])?;
        }
        let icon=item["icon"].as_str().and_then(|s|STANDARD.decode(s).ok()).filter(|b|b.len()==1024);
        let host=view.input["label"].as_str().unwrap_or("TernDock").split(" · ").next()?.to_owned();
        Some((label,format!("{title} · {host} · TD"),icon))
    })();
    if let Some((label,title,icon))=snapshot
        && let Some(window)=session.app.get_webview_window(&label) {
        let _=window.set_title(&title);
        #[cfg(target_os = "macos")]
        sync_window_menu(&window, false);
        if let Some(icon)=icon { let _=window.set_icon(tauri::image::Image::new_owned(icon,16,16)); }
    }
}

pub(super) fn detach(window: &WebviewWindow, session: Arc<Session>) -> Result<(), String> {
    let app = &session.app;
    let label = format!("sunshine-{}", Uuid::new_v4());
    let (title, remember) = {
        let mut view = session.view.lock().unwrap();
        if window.label() != session.root || view.detached.is_some() {
            return Ok(());
        }
        view.detached = Some(label.clone());
        (
            view.input["label"]
                .as_str()
                .unwrap_or("Sunshine")
                .to_owned(),
            view.input["preferences"]["rememberWindow"] == true,
        )
    };
    let popup = crate::desktop_window(app, &label, "index.html#/sunshine")
        .title(format!("{title} · TernDock"))
        .decorations(false)
        .resizable(true)
        .shadow(true)
        .inner_size(1280.0, 720.0)
        .min_inner_size(480.0, 300.0)
        .center()
        .visible(false)
        .build()
        .map_err(|err| {
            session.view.lock().unwrap().detached = None;
            error(err)
        })?;
    refresh_application(&session);
    if position_popup(window, &popup, &session, remember).is_none() {
        track_geometry(&popup, &session);
    }
    // A reconnect replaces the Session, but keeps the same popup. Resolve
    // the current owner on every event and reject events from retired popups.
    let session_id = session.id.clone();
    let handle = app.clone();
    let peer = label.clone();
    popup.on_window_event(move |event| {
        if !matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::CloseRequested { .. }
        ) { return; }
        let Some(streams) = handle.try_state::<Streams>() else { return };
        let session = streams.sessions.lock().unwrap().get(&session_id).cloned();
        let Some(session) = session else { return };
        let app_popup = {
            let view = session.view.lock().unwrap();
            if view.detached.as_deref() != Some(peer.as_str()) { return; }
            view.app_placement.is_some()
        };
        let Some(window) = handle.get_webview_window(&peer) else { return };
        if !app_popup && matches!(event, WindowEvent::CloseRequested { .. }) {
            save_geometry(&window, &session);
        } else {
            track_geometry(&window, &session);
        }
    });
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(12)).await;
        let pending = {
            let mut view = session.view.lock().unwrap();
            if view.detached.as_ref() == Some(&label) && view.owner != label {
                view.detached = None;
                true
            } else {
                false
            }
        };
        if pending {
            let _ = popup.destroy();
            session.emit(json!({"type":"status","message":"独立窗口未能打开，已保留原标签。"}));
        }
    });
    Ok(())
}

pub(super) fn claim(window: &WebviewWindow) -> Result<Value, String> {
    let state = window.state::<Streams>();
    let session = state
        .sessions
        .lock()
        .unwrap()
        .values()
        .find(|s| s.view.lock().unwrap().detached.as_deref() == Some(window.label()))
        .cloned()
        .ok_or("独立窗口已关闭")?;
    // Keep the original tab in control if the OS cannot show the popup.
    // Do not call AppKit while holding the placement or view lock.
    window.show().map_err(error)?;
    let payload = {
        let _guard = session.placement.lock().unwrap();
        let mut view = session.view.lock().unwrap();
        if view.detached.as_deref() != Some(window.label()) || view.stopped {
            return Err("独立窗口已关闭".into());
        }
        if view.owner != window.label() {
            view.discard_pending_drop();
            view.owner = window.label().to_owned();
            view.layout = None;
            if let Some(surface) = &view.surface {
                surface.hide();
            }
        }
        view.input.clone()
    };
    let _ = session.send(json!({"type":"focus","active":false}));
    if let Some(root) = session.app.get_webview_window(&session.root) {
        let _ = root.set_fullscreen(false);
    }
    // Foreground activation is best effort. A visible, unfocused player can
    // still be activated with a click and must receive its session payload.
    let _ = window.set_focus();
    #[cfg(target_os = "macos")]
    sync_window_menu(window, true);
    session.emit(json!({"type":"detached"}));
    Ok(payload)
}

pub(super) fn reattach(window: &WebviewWindow, session: &Session) -> Result<(), String> {
    let root = session
        .app
        .get_webview_window(&session.root)
        .ok_or("原窗口已关闭")?;
    #[cfg(windows)]
    let parent = super::window_id(&root)?;
    if session.view.lock().unwrap().detached.as_deref() != Some(window.label()) {
        return Ok(());
    }
    // The main window may have been hidden in the tray while detached.
    root.show().map_err(error)?;
    save_geometry(window, session);
    {
        let _guard = session.placement.lock().unwrap();
        let mut view = session.view.lock().unwrap();
        if view.detached.as_deref() != Some(window.label()) {
            return Ok(());
        }
        if let Some(surface) = &view.surface {
            #[cfg(windows)]
            surface.place(parent, [0; 4], &[], false).map_err(error)?;
            #[cfg(target_os = "macos")]
            surface.hide();
        }
        if view.owner != session.root {
            view.discard_pending_drop();
            view.owner = session.root.clone();
        }
        view.layout = None;
        view.detached = None;
        // Late blur events from the popup are rejected after the owner flips.
        // Release its held inputs before the original tab can claim focus.
        let _ = session.send(json!({"type":"focus","active":false}));
    }
    let _ = root.unminimize();
    let _ = root.set_focus();
    session.emit(json!({"type":"attached"}));
    window.destroy().map_err(error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_restore_tracks_work_area_edges_and_keeps_a_missing_display_until_moved() {
        let mut g: Geometry = serde_json::from_value(json!({
            "x":-1200, "y":60, "width":1200, "height":800, "scale":1.0, "manual_size":true
        })).unwrap();
        let anchor = AppAnchor::capture(g, 1, PhysicalPosition::new(-1920, 60), PhysicalSize::new(1920, 1020));
        g.anchor = Some(anchor);
        g.rescale(1.5);
        let origin = PhysicalPosition::new(1920, -120);
        let area = PhysicalSize::new(2560, 1400);
        anchor.restore(&mut g, origin, area);
        assert_eq!((g.x, g.y, g.width, g.height), (2680, -120, 1800, 1200));

        let mut fallback = Geometry { x: 150, y: 60, width: 900, height: 600, ..g };
        fallback.anchor = Some(AppAnchor::capture(fallback, 2, PhysicalPosition::new(0, 0), PhysicalSize::new(1200, 720)));
        let placement = AppPlacement { preferred: g, shown: fallback };
        assert_eq!(placement.remember(fallback).anchor.unwrap().monitor, 1);
        assert_eq!(placement.remember(Geometry { x: 0, ..fallback }).anchor.unwrap().monitor, 2);
    }

    #[test]
    fn app_window_slots_follow_verified_application_identity_without_titles() {
        let mut parent = super::super::View {
            input: json!({"nativePluginId":"terndock.remote", "port":45970}),
            adapter_grant: Some(json!({"peerId":"ab".repeat(32)})),
            adapter_surfaces: Some(json!({"surfaces":[
                {"kind":"app","id":"app:code","title":"Editor"},
                {"kind":"window","id":"window:1","parentId":"app:code","title":"private.txt"},
                {"kind":"window","id":"window:2","parentId":"window:1","title":"Save"}
            ]})),
            ..Default::default()
        };
        let scope = geometry_scope(&parent, "window:2").unwrap();
        assert_eq!(geometry_scope(&parent, "app:code").as_ref(), Some(&scope));
        assert!(!scope.contains("private.txt") && !scope.contains("window:"));
        let mut child = super::super::View {
            input: json!({"nativeSurfaceId":"window:2"}),
            geometry_scope: Some(scope.clone()),
            ..Default::default()
        };
        let first = geometry_name(&child).unwrap();
        child.geometry_slot = 1;
        assert_ne!(first, geometry_name(&child).unwrap());
        parent.adapter_grant = Some(json!({"peerId":"cd".repeat(32)}));
        assert_ne!(geometry_scope(&parent, "window:2").unwrap(), scope);
        parent.adapter_grant = None;
        assert_eq!(geometry_scope(&parent, "window:2"), None);
    }

    #[test]
    fn app_opens_inside_work_area_even_for_maximized_source() {
        let mut g: Geometry = serde_json::from_value(json!({
            "x":640,"y":151,"width":1808,"height":1440,"maximized":false,"scale":2.0
        })).unwrap();
        let area = PhysicalSize::new(3840, 2080);
        let preferred = g;
        g.fit_app((3840, 1742, Some(192)), area, 2.0);
        assert_eq!((g.width, g.height), (2880, 1307));
        let placement = AppPlacement { preferred, shown: g };
        assert!(!placement.remember(g).manual_size);
        assert!(placement.remember(Geometry { width: 1600, ..g }).manual_size);
        g.fit_app((2000, 1600, Some(192)), area, 1.0);
        assert_eq!((g.width, g.height), (1000, 800));
        g.fit_app((900, 600, Some(96)), area, 2.0);
        assert_eq!((g.width, g.height), (1800, 1200));
        g.fit_app((1200, 2000, None), area, 2.0);
        assert_eq!((g.width, g.height), (936, 1560));
    }

    #[test]
    fn app_frames_preserve_user_size_through_aspect_switches_and_moves() {
        let mut preferred = Geometry { x: 0, y: 0, width: 2560, height: 1440, scale: Some(2.0), maximized: false, manual_size: true, anchor: None };
        let area = PhysicalSize::new(3840, 2080);
        for frame in [(3840, 1742), (1918, 1522), (3840, 1742)] {
            let mut shown = preferred;
            shown.fit_app((frame.0, frame.1, None), area, 2.0);
            assert_eq!((shown.width, shown.height), (2560, 1440));
            let placement = AppPlacement { preferred, shown };
            let manual = placement.remember(Geometry { width: 1630, height: 970, ..shown });
            assert_eq!((manual.width, manual.height), (1630, 970));
            preferred = placement.remember(Geometry { x: 90, y: 50, ..shown });
            assert_eq!((preferred.x, preferred.y, preferred.width, preferred.height), (90, 50, 2560, 1440));
            let moved = placement.remember(Geometry {
                width: shown.width.div_ceil(2), height: shown.height.div_ceil(2), scale: Some(1.0), ..shown
            });
            assert_eq!((moved.width, moved.height), (1280, 720));
        }
    }

    #[test]
    fn detached_popup_uses_the_destination_display_even_before_the_move() {
        for (current, target, x, y) in [(2.0, 1.0, 2208, 40), (1.0, 2.0, -3217, -43)] {
            let origin = PhysicalPosition::new(x, y);
            let size = PhysicalSize::new(961, 601);
            let position = popup_position(origin, target);
            let dimensions = popup_size(size, target);
            if cfg!(target_os = "macos") {
                // Tao still has the old window's backing scale at this point.
                assert_eq!(position.to_logical::<f64>(current), origin.to_logical::<f64>(target));
                assert_eq!(dimensions.to_logical::<f64>(current), size.to_logical::<f64>(target));
            } else {
                assert_eq!(position, tauri::Position::Physical(origin));
                assert_eq!(dimensions, tauri::Size::Physical(size));
            }
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_detached_bounds_compare_mixed_displays_in_one_coordinate_space() {
        let primary = (PhysicalPosition::new(0, 0), PhysicalSize::new(3456, 2234));
        let external = (PhysicalPosition::new(1728, -120), PhysicalSize::new(1920, 1080));
        // Both windows used to appear completely inside both displays.
        let retina: Geometry = serde_json::from_str(
            r#"{"x":1900,"y":80,"width":1200,"height":720,"scale":2.0}"#,
        ).unwrap();
        let standard: Geometry = serde_json::from_str(
            r#"{"x":2208,"y":50,"width":960,"height":600,"scale":1.0}"#,
        ).unwrap();
        assert_eq!(retina.overlap(primary.0, primary.1, 2.0), 1200 * 720);
        assert_eq!(retina.overlap(external.0, external.1, 1.0), 0);
        assert_eq!(standard.overlap(primary.0, primary.1, 2.0), 0);
        assert_eq!(standard.overlap(external.0, external.1, 1.0), 960 * 600);
    }

    #[test]
    fn detached_bounds_follow_the_display_with_most_area_and_rescale_only_once() {
        let mut saved: Geometry = serde_json::from_str(
            r#"{"x":-100,"y":40,"width":1200,"height":750,"scale":1.25}"#,
        ).unwrap();
        let size = PhysicalSize::new(1920, 1080);
        let origin = PhysicalPosition::new(0, 0);
        assert_eq!(saved.overlap(PhysicalPosition::new(-1920, 0), size, 1.25), 100 * 750);
        assert_eq!(saved.overlap(origin, size, 1.25), 1100 * 750);
        assert_eq!(saved.overlap(PhysicalPosition::new(0, -1080), size, 1.25), 0);
        saved.rescale(1.5);
        saved.rescale(1.5);
        let expected = if cfg!(target_os = "macos") { (-120, 48) } else { (-100, 40) };
        assert_eq!((saved.x, saved.y), expected);
        saved.fit(origin, size, 1.5);
        assert_eq!((saved.x, saved.y, saved.width, saved.height), (0, expected.1, 1440, 900));
        saved.rescale(1.0);
        assert_eq!((saved.width, saved.height), (960, 600));
    }

    #[test]
    fn detached_geometry_restores_legacy_bounds_and_keeps_controls_on_screen() {
        let mut saved: Geometry = serde_json::from_str("[-900,600,1280,760]").unwrap();
        assert!(!saved.maximized);
        assert_eq!(saved.overlap(PhysicalPosition::new(-1600, 20), PhysicalSize::new(1600, 880), 1.5), 900 * 300);
        saved.rescale(1.5);
        assert_eq!((saved.x, saved.y, saved.width, saved.height), (-900, 600, 1280, 760));
        saved.fit(
            PhysicalPosition::new(-1600, 20),
            PhysicalSize::new(1600, 880),
            1.5,
        );
        assert_eq!((saved.x, saved.y), (-1280, 140));
        saved.maximized = true;
        let mut restored: Geometry = serde_json::from_value(json!(saved)).unwrap();
        assert!(restored.maximized);
        restored.fit(
            PhysicalPosition::new(0, 0),
            PhysicalSize::new(1024, 720),
            2.0,
        );
        assert_eq!(
            (restored.x, restored.y, restored.width, restored.height),
            (0, 0, 1024, 720)
        );
    }
}
