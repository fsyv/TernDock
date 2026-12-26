use std::ffi::OsStr;

use serde::Serialize;
use tauri::WebviewWindow;

#[cfg(windows)]
mod windows;

pub const HIDDEN_ARG: &str = "--hidden";
#[cfg(windows)]
pub const HOST_ARG: &str = "--td-host";

#[cfg(windows)]
pub(crate) fn launched_for_host() -> bool {
    std::env::args_os().skip(1).any(|arg| arg == HOST_ARG)
}

#[cfg(windows)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum StartMode {
    Desktop,
    Host,
    Both,
    Ignore,
}

#[cfg(windows)]
pub(crate) fn start_mode(host_arg: bool, desktop_item: bool, active_host: bool) -> StartMode {
    match (host_arg && !desktop_item, active_host) {
        (true, true) => StartMode::Host,
        (true, false) => StartMode::Ignore,
        (false, true) => StartMode::Both,
        (false, false) => StartMode::Desktop,
    }
}

#[cfg(all(test, windows))]
#[test]
fn host_login_is_independent_of_desktop_autostart_and_launch_order() {
    assert_eq!(start_mode(true, false, true), StartMode::Host);
    assert_eq!(start_mode(true, false, false), StartMode::Ignore);
    for first_is_host in [false, true] {
        assert_eq!(start_mode(first_is_host, true, true), StartMode::Both);
        assert_eq!(start_mode(first_is_host, true, false), StartMode::Desktop);
    }
}

#[cfg(windows)]
pub(crate) fn host_launch(identifier: &str, enabled: Option<bool>) -> Result<bool, String> {
    if cfg!(debug_assertions) {
        return if enabled == Some(true) {
            Err("请使用安装版开启登录后自动共享。".into())
        } else {
            Ok(false)
        };
    }
    let name = format!("TernDock TD Host ({identifier})");
    let item = windows::LoginItem::for_host(&name).map_err(|e| e.to_string())?;
    if let Some(value) = enabled {
        item.set_host_enabled(value).map_err(|e| e.to_string())?;
    }
    item.enabled().map_err(|e| e.to_string())
}

#[cfg(windows)]
pub(crate) fn also_launch_desktop(identifier: &str) -> bool {
    windows::LoginItem::for_app(identifier)
        .and_then(|item| item.enabled())
        .unwrap_or(false)
}

pub fn launched_hidden() -> bool {
    #[cfg(target_os = "macos")]
    let launched_at_login = netcatty_macos_login::launched_at_login();
    #[cfg(not(target_os = "macos"))]
    let launched_at_login = false;

    launched_at_login
        || std::env::args_os()
            .skip(1)
            .any(|arg| arg == OsStr::new(HIDDEN_ARG))
}

#[derive(Serialize)]
pub struct LaunchStatus {
    success: bool,
    enabled: bool,
    supported: bool,
}

#[tauri::command]
pub fn auto_launch(window: WebviewWindow, enabled: Option<bool>) -> Result<LaunchStatus, String> {
    if !matches!(window.label(), "main" | "settings") {
        return Err("This window cannot manage the login item".into());
    }
    #[cfg(windows)]
    let supported = !cfg!(debug_assertions);
    #[cfg(target_os = "macos")]
    let supported = !cfg!(debug_assertions) && netcatty_macos_login::supported();
    #[cfg(not(any(windows, target_os = "macos")))]
    let supported = false;

    if !supported {
        return Ok(LaunchStatus {
            success: true,
            enabled: false,
            supported,
        });
    }
    let current = status(&window, enabled);
    if let Err(error) = &current {
        eprintln!("Could not read the TernDock login item: {error}");
    }
    Ok(LaunchStatus {
        success: current.is_ok(),
        enabled: current.unwrap_or(false),
        supported,
    })
}

#[cfg(windows)]
fn status(window: &WebviewWindow, enabled: Option<bool>) -> Result<bool, String> {
    use tauri::Manager;

    let launch = windows::LoginItem::for_app(&window.config().identifier)
        .map_err(|error| error.to_string())?;
    if let Some(enabled) = enabled
        && let Err(error) = launch.set_enabled(enabled)
    {
        eprintln!("Could not update the TernDock login item: {error}");
    }
    launch.enabled().map_err(|error| error.to_string())
}

#[cfg(target_os = "macos")]
fn status(_: &WebviewWindow, enabled: Option<bool>) -> Result<bool, String> {
    if let Some(enabled) = enabled
        && let Err(error) = netcatty_macos_login::set_enabled(enabled)
    {
        eprintln!("Could not update the TernDock login item: {error}");
    }
    netcatty_macos_login::enabled()
}

#[cfg(not(any(windows, target_os = "macos")))]
fn status(_: &WebviewWindow, _: Option<bool>) -> Result<bool, String> {
    Ok(false)
}
