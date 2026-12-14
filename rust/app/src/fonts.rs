use tauri::{Manager, WebviewWindow, ipc::Response};

#[tauri::command]
pub async fn system_font_families(window: WebviewWindow) -> Result<Vec<String>, String> {
    let label = window.label();
    if !(crate::desktop_tray::is_session_window(label)
        || matches!(label, "settings" | "tray-panel")
        || label.starts_with("editor-window-")
        || label.starts_with("sunshine-"))
    {
        return Err("Font discovery requires an application window".into());
    }

    #[cfg(windows)]
    let list = netcatty_windows_webview::fonts::families;
    #[cfg(target_os = "macos")]
    let list = netcatty_macos_login::font_families;
    #[cfg(not(any(windows, target_os = "macos")))]
    let list = Vec::<String>::new;

    tauri::async_runtime::spawn_blocking(list)
        .await
        .map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn terminal_ligature_font(
    window: WebviewWindow,
    family: String,
) -> Result<Response, String> {
    if !crate::desktop_tray::is_session_window(window.label()) {
        return Err("Terminal fonts require a session window".into());
    }
    window.state::<crate::app_lock::AppLock>().require_unlocked()?;
    #[cfg(windows)]
    let bytes = tauri::async_runtime::spawn_blocking(move || {
        netcatty_windows_webview::fonts::ligature_font(&family)
    })
    .await
    .map_err(|error| error.to_string())?;
    #[cfg(not(windows))]
    let bytes = {
        let _ = family;
        Vec::<u8>::new()
    };
    Ok(Response::new(bytes))
}
