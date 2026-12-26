use std::sync::Mutex;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{
    AppHandle, Emitter, Manager, PhysicalPosition, PhysicalRect, PhysicalSize, Rect, WebviewWindow,
    WindowEvent,
};

const TRAY: &str = "netcatty";
const PANEL: &str = "tray-panel";
const MENU_DATA: &str = "netcatty:trayPanel:setMenuData";
const REOPEN: &str = "netcatty:app-lock:reopen";
const WINDOW_SHOWN: &str = "netcatty:window:shown";
const WINDOW_WILL_HIDE: &str = "netcatty:window:will-hide";
const WINDOW_FOCUS_REQUESTED: &str = "netcatty:window:focus-requested";

#[derive(Default)]
pub struct DesktopTray(Mutex<State>, tokio::sync::Mutex<()>);

struct State {
    close_to_tray: bool,
    show_icon: bool,
    hidden_start_pinned: bool,
    #[cfg(windows)]
    main_deferred: bool,
    #[cfg(windows)]
    opening_main: bool,
    locked: bool,
    #[cfg(target_os = "macos")]
    fullscreen_hide: Option<uuid::Uuid>,
    panel_generation: u64,
    menu: MenuData,
}

impl Default for State {
    fn default() -> Self {
        Self {
            close_to_tray: false,
            show_icon: true,
            hidden_start_pinned: false,
            #[cfg(windows)]
            main_deferred: false,
            #[cfg(windows)]
            opening_main: false,
            locked: false,
            #[cfg(target_os = "macos")]
            fullscreen_hide: None,
            panel_generation: 0,
            menu: MenuData::default(),
        }
    }
}

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct MenuData {
    sessions: Vec<Value>,
    port_forward_rules: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MenuUpdate {
    sessions: Option<Vec<Value>>,
    port_forward_rules: Option<Vec<Value>>,
}

fn display_data(app: &AppHandle) -> MenuData {
    let tray = app.state::<DesktopTray>();
    let state = tray.0.lock().unwrap();
    if state.locked {
        MenuData::default()
    } else {
        state.menu.clone()
    }
}

pub fn lock_changed(app: &AppHandle, locked: bool) {
    let tray = app.state::<DesktopTray>();
    tray.0.lock().unwrap().locked = locked;
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || refresh_menu(&handle));
}

fn refresh_menu(app: &AppHandle) {
    let data = display_data(app);
    let _ = app.emit_to(PANEL, MENU_DATA, &data);
    #[cfg(target_os = "linux")]
    if let Some(tray) = app.tray_by_id(TRAY)
        && let Err(error) = native_menu(app, &data).and_then(|menu| tray.set_menu(Some(menu)))
    {
        eprintln!("Could not update the system tray menu: {error}");
    }
}

fn create_icon(app: &AppHandle) -> tauri::Result<()> {
    if let Some(tray) = app.tray_by_id(TRAY) {
        return tray.set_visible(true);
    }
    #[cfg(windows)]
    let icon = crate::appearance::tray_icon(app)?;
    #[cfg(not(windows))]
    let png: &[u8] = if cfg!(target_os = "macos") {
        include_bytes!("../../../public/tray-iconTemplate.png")
    } else {
        include_bytes!("../../../public/tray-icon@2x.png")
    };
    #[cfg(not(windows))]
    let icon = tauri::image::Image::from_bytes(png)?;
    let builder = TrayIconBuilder::with_id(TRAY)
        .icon_templated(icon)
        .tooltip("TernDock")
        .show_menu_on_left_click(false)
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                position,
                rect,
                button,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                let result = match button {
                    MouseButton::Left if cfg!(windows) => reveal_main(app).map(|_| ()),
                    MouseButton::Right if cfg!(windows) => {
                        schedule_panel_toggle(app, position, rect);
                        Ok(())
                    }
                    MouseButton::Left if cfg!(target_os = "macos") => {
                        schedule_panel_toggle(app, position, rect);
                        Ok(())
                    }
                    _ => Ok(()),
                };
                if let Err(error) = result {
                    eprintln!("Could not open the system tray window: {error}");
                }
            }
        });
    #[cfg(target_os = "linux")]
    let builder = builder.menu(&native_menu(app, &display_data(app))?);
    builder.build(app)?;
    Ok(())
}

fn hide_icon(app: &AppHandle) -> tauri::Result<()> {
    #[cfg(target_os = "linux")]
    if let Some(tray) = app.tray_by_id(TRAY) {
        // Keep the registered D-Bus object when toggling visibility. Dropping it
        // and reusing its path can race the old AppIndicator's cleanup.
        return tray.set_visible(false);
    }
    #[cfg(not(target_os = "linux"))]
    app.remove_tray_by_id(TRAY);
    Ok(())
}

#[cfg(windows)]
pub fn defer_main(app: &AppHandle, locked: bool) {
    app.state::<DesktopTray>().0.lock().unwrap().main_deferred = true;
    if let Some(tray) = app.tray_by_id(TRAY) {
        let _ = tray.set_tooltip(Some(if locked { "TD Host · 请先解锁 TernDock" } else { "TernDock · TD Host" }));
    }
}

#[cfg(windows)]
pub fn main_deferred(app: &AppHandle) -> bool {
    app.state::<DesktopTray>().0.lock().unwrap().main_deferred
}

pub fn reveal_main(app: &AppHandle) -> tauri::Result<bool> {
    let Some(main) = app.get_webview_window("main") else {
        #[cfg(windows)]
        {
            let tray = app.state::<DesktopTray>();
            let mut state = tray.0.lock().unwrap();
            if !state.main_deferred { return Ok(false); }
            if state.opening_main { return Ok(true); }
            state.opening_main = true;
            drop(state);
            let handle = app.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let result = crate::create_main_window(&handle, false);
                let tray = handle.state::<DesktopTray>();
                let mut state = tray.0.lock().unwrap();
                state.opening_main = false;
                if let Err(error) = result {
                    eprintln!("Could not open TernDock: {error}");
                    return;
                }
                state.main_deferred = false;
                drop(state);
                if let Some(icon) = handle.tray_by_id(TRAY) {
                    let _ = icon.set_tooltip(Some("TernDock"));
                }
                let _ = reveal_main(&handle);
            });
            return Ok(true);
        }
        // A moved terminal can outlive its original window. A Dock click
        // should still recover the remaining session from a minimized state.
        #[cfg(target_os = "macos")]
        if let Some((label, peer)) = app
            .webview_windows()
            .into_iter()
            .filter(|(label, _)| is_session_window(label))
            .min_by_key(|(_, peer)| !peer.is_focused().unwrap_or(false))
        {
            peer.unminimize()?;
            peer.show()?;
            peer.set_focus()?;
            let _ = peer.emit_to(&label, WINDOW_SHOWN, ());
            let _ = peer.emit_to(&label, WINDOW_FOCUS_REQUESTED, ());
            let _ = peer.emit_to(&label, REOPEN, ());
            return Ok(true);
        }
        #[cfg(not(windows))]
        return Ok(false);
    };
    #[cfg(target_os = "macos")]
    cancel_fullscreen_hide(app);
    let reopening = main.is_minimized().unwrap_or(false) || !main.is_visible().unwrap_or(false);
    hide_panel(app);
    main.unminimize()?;
    main.show()?;
    let tray = app.state::<DesktopTray>();
    let mut state = tray.0.lock().unwrap();
    let remove = state.hidden_start_pinned && !state.show_icon;
    state.hidden_start_pinned = false;
    drop(state);
    if remove {
        hide_icon(app)?;
    }
    main.set_focus()?;
    if reopening {
        let _ = main.emit_to("main", WINDOW_SHOWN, ());
    }
    let _ = main.emit_to("main", WINDOW_FOCUS_REQUESTED, ());
    let _ = main.emit_to("main", REOPEN, ());
    Ok(true)
}

pub fn toggle_main(app: &AppHandle) -> tauri::Result<()> {
    let Some(main) = app.get_webview_window("main") else {
        return reveal_main(app).map(|_| ());
    };
    #[cfg(target_os = "macos")]
    if cancel_fullscreen_hide(app) {
        return reveal_main(app).map(|_| ());
    }
    if !main.is_minimized()? && main.is_visible()? && main.is_focused()? {
        hide_main(&main)
    } else {
        reveal_main(app).map(|_| ())
    }
}

pub fn pin_for_hidden_start(app: &AppHandle) -> bool {
    if let Err(error) = create_icon(app) {
        eprintln!("Could not start TernDock in the tray: {error}");
        return false;
    }
    app.state::<DesktopTray>()
        .0
        .lock()
        .unwrap()
        .hidden_start_pinned = true;
    true
}

pub fn show_when_renderer_ready(window: &WebviewWindow) -> bool {
    match window.label() {
        PANEL => false,
        "main" => {
            !window
                .state::<DesktopTray>()
                .0
                .lock()
                .unwrap()
                .hidden_start_pinned
        }
        _ => true,
    }
}

pub fn hide_on_close(app: &AppHandle) -> bool {
    let tray = app.state::<DesktopTray>();
    let state = tray.0.lock().unwrap();
    let hide = state.close_to_tray && (!state.show_icon || app.tray_by_id(TRAY).is_some());
    drop(state);
    #[cfg(windows)]
    let hide = if app.try_state::<crate::plugin_guest::Plugins>().is_some_and(|p| p.has_host_binding())
        && crate::auto_launch::host_launch(&app.config().identifier, None).unwrap_or(false)
    {
        pin_for_hidden_start(app)
    } else { hide };
    let Some(main) = app.get_webview_window("main").filter(|_| hide) else {
        return false;
    };
    hide_main(&main).is_ok()
}

fn hide_main(main: &WebviewWindow) -> tauri::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let already_pending = main
            .state::<DesktopTray>()
            .0
            .lock()
            .unwrap()
            .fullscreen_hide
            .is_some();
        if already_pending || start_fullscreen_hide(main) {
            return Ok(());
        }
    }
    hide_now(main)
}

fn hide_now(main: &WebviewWindow) -> tauri::Result<()> {
    let _ = main.emit_to("main", WINDOW_WILL_HIDE, ());
    main.hide()?;
    #[cfg(windows)]
    crate::plugin_guest::Plugins::hide_main(main.app_handle());
    crate::app_lock::lock_for_background(main.app_handle());
    Ok(())
}

#[cfg(target_os = "macos")]
fn cancel_fullscreen_hide(app: &AppHandle) -> bool {
    app.state::<DesktopTray>()
        .0
        .lock()
        .unwrap()
        .fullscreen_hide
        .take()
        .is_some()
}

#[cfg(target_os = "macos")]
fn start_fullscreen_hide(main: &WebviewWindow) -> bool {
    if !main.is_fullscreen().unwrap_or(false) {
        return false;
    }
    let request = uuid::Uuid::new_v4();
    let app = main.app_handle().clone();
    app.state::<DesktopTray>().0.lock().unwrap().fullscreen_hide = Some(request);
    if main.set_fullscreen(false).is_err() {
        cancel_fullscreen_hide(&app);
        return false;
    }
    let main = main.clone();
    tauri::async_runtime::spawn(async move {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if app.state::<DesktopTray>().0.lock().unwrap().fullscreen_hide != Some(request) {
                return;
            }
            if !main.is_fullscreen().unwrap_or(false) {
                // Let AppKit finish showing the window in its original Space.
                tokio::time::sleep(Duration::from_millis(300)).await;
                break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
        }
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            let tray = handle.state::<DesktopTray>();
            let mut state = tray.0.lock().unwrap();
            if state.fullscreen_hide != Some(request) {
                return;
            }
            state.fullscreen_hide = None;
            drop(state);
            if let Err(error) = hide_now(&main) {
                eprintln!("Could not hide the main window after leaving full screen: {error}");
            }
        });
    });
    true
}

pub fn main_destroyed(app: &AppHandle) {
    #[cfg(target_os = "macos")]
    cancel_fullscreen_hide(app);
    if let Some(panel) = app.get_webview_window(PANEL) {
        let _ = panel.destroy();
    }
    app.remove_tray_by_id(TRAY);
}

pub(crate) fn is_session_window(label: &str) -> bool {
    label == "main" || label.starts_with("session-window-") || label.starts_with("terminal-popup-")
}

fn quit(app: &AppHandle) {
    hide_panel(app);
    #[cfg(windows)]
    if main_deferred(app) {
        crate::plugin_guest::Plugins::close_windows(app);
        app.exit(0);
        return;
    }
    #[cfg(target_os = "macos")]
    if app.get_webview_window("main").is_none()
        && let Some(settings) = app.get_webview_window("settings")
    {
        // Settings can be opened from the app menu after detachment.
        let _ = settings.close();
    }
    for label in app.webview_windows().into_keys() {
        // Cmd+Q must finalize a detached terminal even if the original
        // main window was already destroyed. Cmd+W keeps its handoff path.
        #[cfg(target_os = "macos")]
        let should_close = is_session_window(&label);
        #[cfg(not(target_os = "macos"))]
        let should_close = label.starts_with("session-window-") || label == "main";
        if should_close {
            crate::log_shutdown::close_after_log_shutdown(app.clone(), label);
        }
    }
}

fn hide_panel(app: &AppHandle) {
    let Some(window) = app.get_webview_window(PANEL) else {
        return;
    };
    if !window.is_visible().unwrap_or(false) || window.hide().is_err() {
        return;
    }
    let generation = next_panel_generation(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(20)).await;
        let handle = app.clone();
        let _ = app.run_on_main_thread(move || {
            if handle
                .state::<DesktopTray>()
                .0
                .lock()
                .unwrap()
                .panel_generation
                == generation
                && !window.is_visible().unwrap_or(true)
            {
                let _ = window.destroy();
            }
        });
    });
}

fn next_panel_generation(app: &AppHandle) -> u64 {
    let tray = app.state::<DesktopTray>();
    let mut state = tray.0.lock().unwrap();
    state.panel_generation = state.panel_generation.wrapping_add(1);
    state.panel_generation
}

fn schedule_panel_toggle(app: &AppHandle, cursor: PhysicalPosition<f64>, rect: Rect) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let tray = app.state::<DesktopTray>();
        let _toggle = tray.1.lock().await;
        if app.tray_by_id(TRAY).is_some()
            && let Err(error) = toggle_panel(&app, cursor, rect)
        {
            eprintln!("Could not open the system tray panel: {error}");
        }
    });
}

fn toggle_panel(app: &AppHandle, cursor: PhysicalPosition<f64>, rect: Rect) -> tauri::Result<()> {
    if app
        .get_webview_window(PANEL)
        .is_some_and(|window| window.is_visible().unwrap_or(false))
    {
        hide_panel(app);
        return Ok(());
    }
    let anchor = |scale| {
        let size = rect.size.to_physical::<f64>(scale);
        if size.width <= 0.0 || size.height <= 0.0 {
            (cursor, PhysicalSize::new(1.0, 1.0))
        } else {
            (rect.position.to_physical::<f64>(scale), size)
        }
    };
    let (point, _) = anchor(1.0);
    let monitor = app
        .monitor_from_point(point.x, point.y)?
        .or(app.primary_monitor()?);
    let panel = if let Some(panel) = app.get_webview_window(PANEL) {
        panel
    } else {
        let locked = app.state::<DesktopTray>().0.lock().unwrap().locked;
        let panel = crate::desktop_window(app, PANEL, "index.html#/tray")
            .title("TernDock Tray")
            .inner_size(360.0, 520.0)
            .visible(false)
            .decorations(false)
            .resizable(false)
            .maximizable(false)
            .minimizable(false)
            .transparent(true)
            .skip_taskbar(true)
            .always_on_top(true)
            .content_protected(locked)
            .build()?;
        let app = app.clone();
        panel.on_window_event(move |event| match event {
            WindowEvent::Focused(false) => hide_panel(&app),
            WindowEvent::CloseRequested { api, .. } => {
                api.prevent_close();
                let _ = app.emit_to(PANEL, "netcatty:trayPanel:closeRequest", ());
                hide_panel(&app);
            }
            _ => {}
        });
        panel
    };
    if app.get_webview_window("main").is_none() || app.tray_by_id(TRAY).is_none() {
        return panel.destroy();
    }
    if let Some(monitor) = monitor {
        let scale = monitor.scale_factor();
        let (point, size) = anchor(scale);
        let (position, extent) = panel_bounds(point, size, monitor.work_area(), scale);
        panel.set_size(extent)?;
        panel.set_position(position)?;
    }
    let generation = next_panel_generation(app);
    panel.show()?;
    panel.set_focus()?;
    let _ = panel.emit_to(PANEL, REOPEN, ());
    refresh_menu(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if app
                .state::<DesktopTray>()
                .0
                .lock()
                .unwrap()
                .panel_generation
                != generation
                || !panel.is_visible().unwrap_or(false)
            {
                return;
            }
            let _ = panel.emit_to(PANEL, "netcatty:trayPanel:refresh", ());
        }
    });
    Ok(())
}

fn panel_bounds(
    point: PhysicalPosition<f64>,
    icon: PhysicalSize<f64>,
    area: &PhysicalRect<i32, u32>,
    scale: f64,
) -> (PhysicalPosition<i32>, PhysicalSize<u32>) {
    let width = (360.0 * scale).round().min(f64::from(area.size.width));
    let height = (520.0 * scale).round().min(f64::from(area.size.height));
    let left = f64::from(area.position.x);
    let top = f64::from(area.position.y);
    let right = left + f64::from(area.size.width);
    let bottom = top + f64::from(area.size.height);
    let below = point.y + icon.height + 6.0 * scale;
    let above = point.y - height - 6.0 * scale;
    let x = (point.x + (icon.width - width) / 2.0).clamp(left, right - width);
    let y = if below + height <= bottom || above < top {
        below
    } else {
        above
    }
    .clamp(top, bottom - height);
    (
        PhysicalPosition::new((x + 0.5).floor() as i32, (y + 0.5).floor() as i32),
        PhysicalSize::new(width as u32, height as u32),
    )
}

fn send_to_main(app: &AppHandle, event: &str, id: String) -> tauri::Result<bool> {
    let Some(main) = app.get_webview_window("main") else {
        return Ok(false);
    };
    main.emit_to("main", event, id)?;
    Ok(true)
}

#[tauri::command]
pub fn tray_preferences(
    window: WebviewWindow,
    kind: &str,
    enabled: Option<bool>,
) -> Result<Value, String> {
    if !matches!(window.label(), "main" | "settings") {
        return Err("This window cannot manage the system tray".into());
    }
    let app = window.app_handle();
    let tray = app.state::<DesktopTray>();
    let mut state = tray.0.lock().unwrap();
    let preference = match kind {
        "close" => &mut state.close_to_tray,
        "icon" => &mut state.show_icon,
        _ => return Err("Unknown tray preference".into()),
    };
    let Some(enabled) = enabled else {
        return Ok(json!({ "enabled": *preference }));
    };
    *preference = enabled;
    let show = state.show_icon;
    let pinned = state.hidden_start_pinned;
    drop(state);
    #[cfg(target_os = "macos")]
    if kind == "close" && !enabled {
        cancel_fullscreen_hide(app);
    }
    if show && (kind == "icon" || enabled) {
        create_icon(app).map_err(|error| error.to_string())?;
    } else if !show && !pinned && kind == "icon" {
        hide_panel(app);
        hide_icon(app).map_err(|error| error.to_string())?;
    }
    Ok(json!({ "success": true, "enabled": enabled }))
}

#[tauri::command]
pub fn tray_update_menu(window: WebviewWindow, data: MenuUpdate) -> Result<Value, String> {
    if window.label() != "main" {
        return Err("This window cannot update the system tray".into());
    }
    let tray = window.state::<DesktopTray>();
    {
        let mut state = tray.0.lock().unwrap();
        if let Some(sessions) = data.sessions {
            state.menu.sessions = sessions;
        }
        if let Some(rules) = data.port_forward_rules {
            state.menu.port_forward_rules = rules;
        }
    }
    refresh_menu(window.app_handle());
    Ok(json!({ "success": true }))
}

#[tauri::command]
pub fn tray_panel(
    window: WebviewWindow,
    action: &str,
    id: Option<String>,
) -> Result<Value, String> {
    let app = window.app_handle();
    if action == "open" && window.label() == "main" {
        return reveal_main(app)
            .map(|success| json!({ "success": success }))
            .map_err(|error| error.to_string());
    }
    if window.label() != PANEL {
        return Err("This window cannot perform tray panel actions".into());
    }
    let success = match action {
        "data" => return Ok(json!(display_data(app))),
        "hide" => {
            hide_panel(app);
            true
        }
        "open" => reveal_main(app).map_err(|error| error.to_string())?,
        "quit" => {
            quit(app);
            true
        }
        action => {
            app.state::<crate::app_lock::AppLock>().require_unlocked()?;
            let id = id
                .filter(|id| !id.is_empty())
                .ok_or("Missing tray item identifier")?;
            let event = match action {
                "jump" => "netcatty:trayPanel:jumpToSession",
                "connect" => "netcatty:trayPanel:connectToHost",
                "forward" => "netcatty:trayPanel:startPortForward",
                "close" => "netcatty:trayPanel:closeSession",
                _ => return Err("Unknown tray action".into()),
            };
            if action == "connect" {
                reveal_main(app).map_err(|error| error.to_string())?;
            }
            send_to_main(app, event, id).map_err(|error| error.to_string())?
        }
    };
    Ok(json!({ "success": success }))
}

#[cfg(target_os = "linux")]
fn native_menu(app: &AppHandle, data: &MenuData) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{MenuBuilder, MenuItem};

    let mut menu = MenuBuilder::new(app)
        .text("netcatty-tray-open", "Open Main Window")
        .separator();
    if !data.sessions.is_empty() {
        menu = menu.item(&MenuItem::with_id(
            app,
            "netcatty-tray-sessions",
            "Sessions",
            false,
            None::<&str>,
        )?);
        for session in &data.sessions {
            let Some(id) = session["id"].as_str() else {
                continue;
            };
            let label = session["hostLabel"]
                .as_str()
                .filter(|label| !label.is_empty())
                .or(session["label"].as_str())
                .unwrap_or_default();
            let status = match session["status"].as_str() {
                Some("connected") => "Connected",
                Some("connecting") => "Connecting",
                _ => "Disconnected",
            };
            menu = menu.text(
                format!("netcatty-tray-session/{id}"),
                format!("  {label}  ({status})"),
            );
        }
        menu = menu.separator();
    }
    if !data.port_forward_rules.is_empty() {
        menu = menu.item(&MenuItem::with_id(
            app,
            "netcatty-tray-forwards",
            "Port Forwarding",
            false,
            None::<&str>,
        )?);
        for rule in &data.port_forward_rules {
            let Some(id) = rule["id"].as_str() else {
                continue;
            };
            let kind = match rule["type"].as_str() {
                Some("local") => "L",
                Some("remote") => "R",
                _ => "D",
            };
            let status = match rule["status"].as_str() {
                Some("active") => "Active",
                Some("connecting") => "Connecting",
                Some("error") => "Error",
                _ => "Inactive",
            };
            let ports = if kind == "D" {
                rule["localPort"].to_string()
            } else {
                format!(
                    "{} → {}:{}",
                    rule["localPort"],
                    rule["remoteHost"].as_str().unwrap_or_default(),
                    rule["remotePort"]
                )
            };
            let label = rule["label"]
                .as_str()
                .filter(|label| !label.is_empty())
                .unwrap_or(&ports);
            menu = menu.item(&MenuItem::with_id(
                app,
                format!("netcatty-tray-forward/{id}"),
                format!("  [{kind}] {label}  ({status})"),
                status != "Connecting",
                None::<&str>,
            )?);
        }
        menu = menu.separator();
    }
    menu.text("netcatty-tray-quit", "Quit").build()
}

// Tauri's default File and Window menus both bind Cmd+W directly to the
// native window. Route it through the active renderer so it can dismiss a
// dialog, close one tab or honour a reassigned shortcut first.
#[cfg(target_os = "macos")]
pub(crate) fn macos_menu(app: &AppHandle) -> tauri::Result<tauri::menu::Menu<tauri::Wry>> {
    use tauri::menu::{
        AboutMetadata, HELP_SUBMENU_ID, Menu, MenuItem, SubmenuBuilder, WINDOW_SUBMENU_ID,
    };
    let package = app.package_info();
    let close = MenuItem::with_id(app, "terndock-close", "Close", true, Some("CmdOrCtrl+W"))?;
    let quit = MenuItem::with_id(
        app,
        "netcatty-tray-quit",
        "Quit TernDock",
        true,
        Some("CmdOrCtrl+Q"),
    )?;
    let application = SubmenuBuilder::new(app, &package.name)
        .about(Some(AboutMetadata {
            name: Some(package.name.clone()),
            version: Some(crate::windows_version::display(
                &package.version.to_string(),
            )),
            ..Default::default()
        }))
        .separator()
        // The renderer owns the configurable Cmd+, shortcut.
        .text("terndock-settings", "Settings…")
        .separator()
        .services()
        .separator()
        .hide()
        .hide_others()
        .show_all()
        .separator()
        .item(&quit)
        .build()?;
    let file = SubmenuBuilder::new(app, "File").item(&close).build()?;
    let edit = SubmenuBuilder::new(app, "Edit")
        .undo()
        .redo()
        .separator()
        .cut()
        .copy()
        .paste()
        .select_all()
        .build()?;
    let view = SubmenuBuilder::new(app, "View").fullscreen().build()?;
    let window = SubmenuBuilder::with_id(app, WINDOW_SUBMENU_ID, "Window")
        .minimize()
        .maximize()
        .separator()
        .text("netcatty-tray-open", "Show TernDock")
        .build()?;
    let help = SubmenuBuilder::with_id(app, HELP_SUBMENU_ID, "Help").build()?;
    Menu::with_items(app, &[&application, &file, &edit, &view, &window, &help])
}

#[cfg(any(target_os = "macos", test))]
fn handles_command_close(label: &str) -> bool {
    is_session_window(label) || label == "settings" || label.starts_with("editor-window-")
}

pub fn menu_event(app: &AppHandle, event: tauri::menu::MenuEvent) {
    let id = event.id().as_ref();
    match id {
        #[cfg(target_os = "macos")]
        "terndock-settings" => {
            if app
                .state::<crate::app_lock::AppLock>()
                .require_unlocked()
                .is_err()
            {
                let _ = reveal_main(app);
                return;
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if let Err(error) = crate::settings_window(app, true).await {
                    eprintln!("Could not show settings: {error}");
                }
            });
        }
        #[cfg(target_os = "macos")]
        "terndock-close" => {
            let Some(window) = app.get_focused_window() else {
                return;
            };
            if handles_command_close(window.label()) {
                let _ = app.emit_to(
                    tauri::EventTarget::webview_window(window.label()),
                    "netcatty:window:command-close",
                    (),
                );
            } else {
                let _ = window.close();
            }
        }
        "netcatty-tray-open" => {
            let _ = reveal_main(app);
        }
        "netcatty-tray-quit" => quit(app),
        #[cfg(target_os = "linux")]
        id => {
            let data = display_data(app);
            if let Some(id) = id.strip_prefix("netcatty-tray-session/")
                && let Some(session) = data.sessions.iter().find(|session| session["id"] == id)
            {
                if session["poppedOut"] != true && session["aiHidden"] != true {
                    let _ = reveal_main(app);
                }
                let _ = send_to_main(app, "netcatty:tray:focusSession", id.to_owned());
            } else if let Some(id) = id.strip_prefix("netcatty-tray-forward/")
                && let Some(rule) = data.port_forward_rules.iter().find(|rule| rule["id"] == id)
                && rule["status"] != "connecting"
            {
                let _ = reveal_main(app);
                let start = rule["status"] != "active" && rule["canStop"] != true;
                let _ = app.emit_to("main", "netcatty:tray:togglePortForward", (id, start));
            }
        }
        #[cfg(not(target_os = "linux"))]
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_quit_and_background_work_cover_moved_terminals() {
        for label in ["main", "session-window-1", "terminal-popup-1"] {
            assert!(is_session_window(label));
        }
        for label in [
            "main-other",
            "settings",
            "editor-window-1",
            "tray-panel",
            "browser-1",
        ] {
            assert!(!is_session_window(label));
        }
    }

    #[test]
    fn macos_command_close_targets_only_renderers_with_close_handlers() {
        for label in [
            "main",
            "settings",
            "session-window-1",
            "terminal-popup-1",
            "editor-window-1",
        ] {
            assert!(handles_command_close(label));
        }
        for label in ["browser-1", "tray-panel", "main-other"] {
            assert!(!handles_command_close(label));
        }
    }

    #[test]
    fn panel_follows_both_taskbar_edges_and_scales_on_a_secondary_monitor() {
        let area = PhysicalRect {
            position: PhysicalPosition::new(0, 0),
            size: PhysicalSize::new(1920, 1040),
        };
        let original = PhysicalSize::new(360, 520);
        let icon = PhysicalSize::new(24.0, 24.0);
        assert_eq!(
            panel_bounds(PhysicalPosition::new(900.0, 0.0), icon, &area, 1.0),
            (PhysicalPosition::new(732, 30), original),
        );
        assert_eq!(
            panel_bounds(PhysicalPosition::new(1900.0, 1044.0), icon, &area, 1.0),
            (PhysicalPosition::new(1560, 518), original),
        );
        let secondary = PhysicalRect {
            position: PhysicalPosition::new(-1200, -100),
            size: PhysicalSize::new(1200, 600),
        };
        assert_eq!(
            panel_bounds(
                PhysicalPosition::new(-1190.0, -128.0),
                icon,
                &secondary,
                1.5
            ),
            (
                PhysicalPosition::new(-1200, -100),
                PhysicalSize::new(540, 600)
            ),
        );
    }
}
