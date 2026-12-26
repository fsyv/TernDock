use super::{Session, Streams, error, hosts};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent};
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
    // A window can straddle monitors or have its title bar just outside the
    // work area. A single point would pick the wrong monitor in both cases.
    fn overlap(&self, origin: PhysicalPosition<i32>, size: PhysicalSize<u32>) -> u64 {
        let extent = |a: i32, w: u32, b: i32, v: u32| {
            let start = i64::from(a.max(b));
            let end = (i64::from(a) + i64::from(w)).min(i64::from(b) + i64::from(v));
            (end - start).max(0) as u64
        };
        extent(self.x, self.width, origin.x, size.width)
            * extent(self.y, self.height, origin.y, size.height)
    }

    fn rescale(&mut self, scale: f64) {
        if let Some(old) = self.scale.filter(|s| (0.5..=10.0).contains(s)) {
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

fn geometry_name(session: &Session) -> Option<String> {
    let view = session.view.lock().unwrap();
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
        .join(geometry_name(session)?);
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
    let target = previous.and_then(|saved| {
        window.available_monitors().ok()?.into_iter().filter_map(|monitor| {
            let area = monitor.work_area();
            let overlap = saved.overlap(area.position, area.size);
            (overlap > 0).then_some((overlap, monitor))
        }).max_by_key(|(overlap, _)| *overlap)
    });
    let center = target.is_none();
    let monitor = target.map(|(_, monitor)| monitor)
        .or_else(|| owner.current_monitor().ok().flatten())
        .or_else(|| window.primary_monitor().ok().flatten())?;
    let area = monitor.work_area();
    let scale = monitor.scale_factor();
    let mut saved = previous.unwrap_or(Geometry {
        x: 0, y: 0, width: 1280, height: 720, maximized: false, scale: Some(1.0), manual_size: false,
    });
    saved.rescale(scale);
    let preferred = saved;
    if let Some(frame) = frame {
        saved.fit_app(frame, area.size, scale);
    }
    saved.fit(area.position, area.size, scale);
    if center {
        // Open new sessions on the invoking display, also after undocking.
        let shift = if slot == 0 { 0 } else { ((slot % 6 + 1) as f64 * 20.0 * scale) as i32 };
        saved.x = area.position.x + ((area.size.width - saved.width) / 2) as i32 + shift;
        saved.y = area.position.y + ((area.size.height - saved.height) / 2) as i32 + shift;
        saved.fit(area.position, area.size, scale);
    }
    // Let Windows process the move to the target DPI before applying the
    // physical client size, otherwise WM_DPICHANGED rescales it a second time.
    window.set_position(area.position).ok()?;
    window
        .set_size(PhysicalSize::new(saved.width, saved.height))
        .ok()?;
    window
        .set_position(PhysicalPosition::new(saved.x, saved.y))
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
    if window.is_maximized().ok()? {
        session
            .view
            .lock()
            .unwrap()
            .window_geometry
            .as_mut()?
            .maximized = true;
        return Some(());
    }
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    if size.width == 0 || size.height == 0 {
        return Some(());
    }
    let scale = window.scale_factor().ok();
    session.view.lock().unwrap().window_geometry = Some(Geometry {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized: false,
        manual_size: false,
        scale,
    });
    Some(())
}

fn save_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    if session.view.lock().unwrap().input["preferences"]["rememberWindow"] != true {
        return None;
    }
    track_geometry(window, session);
    let geometry = {
        let view = session.view.lock().unwrap();
        let current = view.window_geometry?;
        view.app_placement.map_or(current, |placement| placement.remember(current))
    };
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join(geometry_name(session)?);
    hosts::write(&path, &serde_json::to_vec(&geometry).ok()?).ok()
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
    let weak = Arc::downgrade(&session);
    let handle = app.clone();
    let peer = label.clone();
    popup.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::CloseRequested { .. }
        ) && let Some(session) = weak.upgrade()
            && let Some(window) = handle.get_webview_window(&peer)
        {
            if matches!(event, WindowEvent::CloseRequested { .. }) {
                save_geometry(&window, &session);
            } else {
                track_geometry(&window, &session);
            }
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
        view.owner = session.root.clone();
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
        let mut preferred = Geometry { x: 0, y: 0, width: 2560, height: 1440, scale: Some(2.0), maximized: false, manual_size: true };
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
    fn detached_bounds_follow_the_display_with_most_area_and_rescale_only_once() {
        let mut saved: Geometry = serde_json::from_str(
            r#"{"x":-100,"y":40,"width":1200,"height":750,"scale":1.25}"#,
        ).unwrap();
        let size = PhysicalSize::new(1920, 1080);
        let origin = PhysicalPosition::new(0, 0);
        assert_eq!(saved.overlap(PhysicalPosition::new(-1920, 0), size), 100 * 750);
        assert_eq!(saved.overlap(origin, size), 1100 * 750);
        assert_eq!(saved.overlap(PhysicalPosition::new(0, -1080), size), 0);
        saved.rescale(1.5);
        saved.rescale(1.5);
        saved.fit(origin, size, 1.5);
        assert_eq!((saved.x, saved.y, saved.width, saved.height), (0, 40, 1440, 900));
        saved.rescale(1.0);
        assert_eq!((saved.width, saved.height), (960, 600));
    }

    #[test]
    fn detached_geometry_restores_legacy_bounds_and_keeps_controls_on_screen() {
        let mut saved: Geometry = serde_json::from_str("[-900,600,1280,760]").unwrap();
        assert!(!saved.maximized);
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
