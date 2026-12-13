use serde_json::Value;
use tauri::{Emitter, EventTarget, Manager, WebviewWindow};

#[cfg(target_os = "macos")]
#[tauri::command]
pub fn set_window_theme(window: WebviewWindow, theme: &str) -> Result<bool, String> {
    let label = window.label();
    if !crate::desktop_tray::is_session_window(label)
        && label != "settings"
        && !label.starts_with("editor-window-")
    {
        return Ok(false);
    }
    // On AppKit this is application-wide. None restores OS preference
    // tracking in both the native panels and WebKit's color media queries.
    let theme = match theme {
        "dark" => Some(tauri::Theme::Dark),
        "light" => Some(tauri::Theme::Light),
        "system" => None,
        _ => return Err("Unknown theme".into()),
    };
    window.set_theme(theme).map_err(|error| error.to_string())?;
    Ok(true)
}

#[cfg(windows)]
#[tauri::command]
pub fn get_system_info() -> Value {
    let (username, hostname) = netcatty_windows_webview::desktop::local_identity();
    serde_json::json!({"username": username, "hostname": hostname})
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn get_system_info() -> Value {
    let (username, hostname) = crate::macos::local_identity().await;
    serde_json::json!({"username": username, "hostname": hostname})
}

#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn confirm_close_busy(window: WebviewWindow, payload: Value) -> bool {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

    let unlocked = || {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()
            .is_ok()
    };
    if !unlocked() {
        return false;
    }
    let field = |key: &str| payload[key].as_str().filter(|s| !s.trim().is_empty());
    let cancel = field("cancelLabel").unwrap_or("Cancel");
    let close = field("closeLabel").unwrap_or("Close");
    if cancel == close {
        return false;
    }
    let (sender, reply) = tokio::sync::oneshot::channel();
    window
        .dialog()
        .message(field("message").unwrap_or("A running process will be terminated."))
        .title(field("title").unwrap_or("Confirm close"))
        .parent(&window)
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            close.into(),
            cancel.into(),
        ))
        .show(move |accepted| {
            let _ = sender.send(accepted);
        });
    reply.await.unwrap_or(false) && unlocked()
}

#[cfg(windows)]
#[tauri::command]
pub async fn confirm_close_busy(window: WebviewWindow, payload: Value) -> bool {
    if window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_err()
    {
        return false;
    }
    let dispatch = window.clone();
    let (sender, reply) = tokio::sync::oneshot::channel();
    let result = dispatch.run_on_main_thread(move || {
        let accepted = window.hwnd().is_ok_and(|hwnd| {
            let field = |key: &str| payload[key].as_str();
            let command = field("command").unwrap_or("unknown");
            let default_message =
                format!("Process \"{command}\" is still running and will be terminated.");
            netcatty_windows_webview::desktop::confirm_close(
                hwnd.0 as isize,
                field("title").unwrap_or("Confirm close"),
                field("message").unwrap_or(&default_message),
                field("cancelLabel").unwrap_or("Cancel"),
                field("closeLabel").unwrap_or("Close"),
            )
        });
        let _ = sender.send(accepted);
    });
    result.is_ok() && reply.await.unwrap_or(false)
}

#[tauri::command]
pub fn settings_changed(window: WebviewWindow, payload: Value) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let Some(key) = payload["key"].as_str() else {
        return Ok(());
    };
    let shared = matches!(
        key,
        "netcatty_window_opacity_v1"
            | "netcatty_window_background_blur_v1"
            | "netcatty_hotkey_scheme_v1"
            | "netcatty_custom_key_bindings_v1"
            | "netcatty_hotkey_recording_v1"
    );
    let app = window.app_handle();
    for label in app.webview_windows().keys() {
        if label != window.label()
            && (matches!(label.as_str(), "main" | "settings")
                || shared
                    && (label.starts_with("session-window-")
                        || label.starts_with("terminal-popup-")
                        || label.starts_with("editor-window-")))
        {
            let _ = app.emit_to(
                EventTarget::webview_window(label),
                "netcatty:settings:changed",
                &payload,
            );
        }
    }
    Ok(())
}
