use netcatty_windows_webview::{appearance, system_keys};
use serde_json::{Value, json};
use tauri::{Emitter, EventTarget, Manager, WebviewWindow, ipc::Channel};

use crate::app_lock::AppLock;

const GRAB_CHANGED: &str = "netcatty:remote-desktop:keyboard-grab-changed";

fn is_desktop_window(label: &str) -> bool {
    label == "main" || label.starts_with("terminal-popup-") || label.starts_with("session-window-")
}

pub fn release(window: &WebviewWindow) {
    if !is_desktop_window(window.label()) {
        return;
    }
    let Ok(hwnd) = window.hwnd() else { return };
    let host = hwnd.0 as isize;
    let window_reply = window.clone();
    let _ = window.with_webview(move |view| {
        system_keys::release(host);
        let _ = appearance::set_keyboard_grab(&view.controller(), host, false);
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
    shortcuts: Channel<Value>,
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
            system_keys::release(host);
            let controller = view.controller();
            let result = appearance::set_keyboard_grab(&controller, host, active)
                .map_err(super::display)
                .and_then(|enabled| {
                    if enabled {
                        if let Err(error) = capture_shortcuts(host, shortcuts) {
                            let _ = appearance::set_keyboard_grab(&controller, host, false);
                            return Err(error.to_string());
                        }
                    }
                    Ok(enabled)
                });
            let _ = tx.send(result);
        })
        .map_err(super::display)?;
    let active = rx.await.map_err(super::display)??;
    Ok(json!({ "success": true, "active": active }))
}

fn capture_shortcuts(host: isize, channel: Channel<Value>) -> std::io::Result<()> {
    // Never run IPC or wait on the renderer in a Windows hook. The worker
    // exits as soon as the grab drops its sender or the WebView goes away.
    let (tx, rx) = std::sync::mpsc::channel::<system_keys::Shortcut>();
    std::thread::Builder::new()
        .name("desktop-shortcuts".into())
        .spawn(move || {
            for key in rx {
                if channel
                    .send(json!([
                        key.vk, key.down, key.repeat, key.meta, key.alt, key.ctrl
                    ]))
                    .is_err()
                {
                    break;
                }
            }
        })?;
    system_keys::capture(host, move |key| tx.send(key).is_ok())
}
