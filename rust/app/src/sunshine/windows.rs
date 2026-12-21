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
}

impl Geometry {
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

fn restore_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join(geometry_name(session)?);
    let mut saved: Geometry = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let monitor = window
        .monitor_from_point(f64::from(saved.x) + 40.0, f64::from(saved.y) + 20.0)
        .ok()??;
    let area = monitor.work_area();
    saved.fit(area.position, area.size, monitor.scale_factor());
    window
        .set_size(PhysicalSize::new(saved.width, saved.height))
        .ok()?;
    window
        .set_position(PhysicalPosition::new(saved.x, saved.y))
        .ok()?;
    session.view.lock().unwrap().window_geometry = Some(saved);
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
    session.view.lock().unwrap().window_geometry = Some(Geometry {
        x: pos.x,
        y: pos.y,
        width: size.width,
        height: size.height,
        maximized: false,
    });
    Some(())
}

fn save_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    if session.view.lock().unwrap().input["preferences"]["rememberWindow"] != true {
        return None;
    }
    track_geometry(window, session);
    let geometry = session.view.lock().unwrap().window_geometry?;
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join(geometry_name(session)?);
    hosts::write(&path, &serde_json::to_vec(&geometry).ok()?).ok()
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
    track_geometry(&popup, &session);
    let slot = session.view.lock().unwrap().geometry_slot;
    if !(remember && restore_geometry(&popup, &session).is_some()) && slot > 0 {
        // A new instance should not completely obscure the first one.
        if let (Ok(Some(monitor)), Ok(pos), Ok(size)) = (popup.current_monitor(), popup.outer_position(), popup.outer_size()) {
            let area = monitor.work_area();
            let shift = ((slot % 6 + 1) as f64 * 20.0 * monitor.scale_factor()) as i32;
            let mut offset = Geometry { x: pos.x + shift, y: pos.y + shift, width: size.width, height: size.height, maximized: false };
            offset.fit(area.position, area.size, monitor.scale_factor());
            let _ = popup.set_position(PhysicalPosition::new(offset.x, offset.y));
        }
    }
    let weak = Arc::downgrade(&session);
    let handle = app.clone();
    let peer = label.clone();
    popup.on_window_event(move |event| {
        if matches!(
            event,
            WindowEvent::Moved(_) | WindowEvent::Resized(_) | WindowEvent::CloseRequested { .. }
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
