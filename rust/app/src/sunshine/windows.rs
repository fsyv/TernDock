use super::{Session, Streams, error, hosts};
use serde_json::{Value, json};
use std::{fs, sync::Arc, time::Duration};
use tauri::{Manager, PhysicalPosition, PhysicalSize, WebviewWindow, WindowEvent};
use uuid::Uuid;

fn restore_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join("window.json");
    let [x, y, width, height]: [i32; 4] = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    let monitor = window
        .monitor_from_point(f64::from(x + 40), f64::from(y + 20))
        .ok()??;
    let size = monitor.size();
    let width = (width.max(480) as u32).min(size.width);
    let height = (height.max(300) as u32).min(size.height);
    window.set_size(PhysicalSize::new(width, height)).ok()?;
    window.set_position(PhysicalPosition::new(x, y)).ok()
}

fn save_geometry(window: &WebviewWindow, session: &Session) -> Option<()> {
    if window.is_fullscreen().ok()?
        || window.is_minimized().ok()?
        || window.is_maximized().ok()?
        || session.view.lock().unwrap().input["preferences"]["rememberWindow"] != true
    {
        return None;
    }
    let pos = window.outer_position().ok()?;
    let size = window.inner_size().ok()?;
    let path = hosts::directory(&session.app, &session.host_id)
        .ok()?
        .join("window.json");
    hosts::write(
        &path,
        &serde_json::to_vec(&[pos.x, pos.y, size.width as i32, size.height as i32]).ok()?,
    )
    .ok()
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
        .decorations(true)
        .inner_size(1280.0, 760.0)
        .min_inner_size(480.0, 300.0)
        .center()
        .visible(false)
        .build()
        .map_err(|err| {
            session.view.lock().unwrap().detached = None;
            error(err)
        })?;
    if remember {
        restore_geometry(&popup, &session);
    }
    let weak = Arc::downgrade(&session);
    let handle = app.clone();
    let peer = label.clone();
    popup.on_window_event(move |event| {
        if matches!(event, WindowEvent::CloseRequested { .. })
            && let Some(session) = weak.upgrade()
            && let Some(window) = handle.get_webview_window(&peer)
        {
            save_geometry(&window, &session);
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
    let payload = {
        let mut view = session.view.lock().unwrap();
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
    window.show().map_err(error)?;
    window.set_focus().map_err(error)?;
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
    }
    root.unminimize().map_err(error)?;
    root.set_focus().map_err(error)?;
    session.emit(json!({"type":"attached"}));
    window.destroy().map_err(error)
}
