use serde_json::{Value, json};
use tauri::{Emitter, EventTarget, Manager, WebviewWindow};

use crate::app_lock::AppLock;

const GRAB_CHANGED: &str = "netcatty:remote-desktop:keyboard-grab-changed";

fn is_desktop_window(label: &str) -> bool {
    label == "main" || label.starts_with("terminal-popup-") || label.starts_with("session-window-")
}

pub fn release(window: &WebviewWindow) {
    if !is_desktop_window(window.label()) {
        return;
    }
    let window_reply = window.clone();
    let _ = window.with_webview(move |view| {
        let _ =
            netcatty_windows_webview::appearance::set_keyboard_grab(&view.controller(), 0, false);
        let _ = window_reply.emit_to(
            EventTarget::webview_window(window_reply.label()),
            GRAB_CHANGED,
            json!({ "active": false }),
        );
    });
}

#[tauri::command]
pub async fn set_remote_desktop_keyboard_grab(
    window: WebviewWindow,
    active: bool,
) -> Result<Value, String> {
    if !is_desktop_window(window.label()) {
        return Err("This window cannot grab remote desktop input".into());
    }
    if active {
        window.state::<AppLock>().require_unlocked()?;
    }
    let host = window.hwnd().map_err(super::display)?.0 as isize;
    let (tx, rx) = tokio::sync::oneshot::channel();
    window
        .with_webview(move |view| {
            let _ = tx.send(
                netcatty_windows_webview::appearance::set_keyboard_grab(
                    &view.controller(),
                    host,
                    active,
                )
                .map_err(super::display),
            );
        })
        .map_err(super::display)?;
    let active = rx.await.map_err(super::display)??;
    Ok(json!({ "success": true, "active": active }))
}
