#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(windows)]
mod ai_cli_discovery;
// MCP client registration shares the CLI runner without the Windows SDK hosts.
#[cfg(target_os = "macos")]
mod ai_cli_discovery {
    pub(crate) mod environment;
    mod process;
    pub(crate) use process::run_mcp_setup;
}
mod ai_privacy;
mod ai_provider;
mod ai_skills;
mod chat_files;
mod clipboard;
mod crash_logs;
mod desktop_settings;
#[cfg(any(windows, target_os = "macos"))]
mod device_checks;
mod app_lock;
#[cfg(windows)]
mod appearance;
mod archive;
mod auto_launch;
#[cfg(windows)]
mod auto_update;
mod cloud_sync;
mod credentials;
#[cfg(windows)]
mod deep_links;
mod desktop_tray;
#[cfg(windows)]
mod desktop_zoom;
mod dialogs;
mod directory_completion;
mod editor_window;
#[cfg(any(windows, target_os = "macos"))]
mod external_mcp;
#[cfg(any(windows, target_os = "macos"))]
mod ai_capabilities;
mod external_links;
mod fonts;
#[cfg(windows)]
mod remote_editor;
mod global_shortcut;
mod host_browser;
mod http_network_proxy;
mod loopback_control;
#[cfg(windows)]
mod local_file_drag;
mod local_files;
mod log_shutdown;
#[cfg(any(target_os = "macos", test))]
mod macos;
#[cfg(any(target_os = "macos", all(test, windows)))]
#[cfg_attr(all(test, windows), allow(dead_code))]
mod mac_native_plugins;
#[cfg(any(windows, target_os = "macos"))]
mod notifications;
mod oauth_callback;
mod open_file;
#[cfg(windows)]
mod plugin_catalog;
#[cfg(windows)]
mod plugin_context;
#[cfg(windows)]
mod plugin_guest;
#[cfg(windows)]
mod plugin_providers;
#[cfg(windows)]
mod plugin_themes;
#[cfg(windows)]
mod plugin_view_badges;
#[cfg(any(windows, target_os = "macos"))]
#[cfg_attr(target_os = "macos", allow(dead_code, unused_imports))]
mod plugins;
mod remote_desktop;
mod scripts;
mod session_logs;
mod session_window;
#[cfg(any(windows, target_os = "macos"))]
mod sunshine;
#[cfg(any(windows, target_os = "macos"))]
mod native_bridge;
mod shell;
mod ssh;
mod stream_terminal;
mod temp_dirs;
mod webview_profile;
mod terminal;
mod terminal_popup;
mod tool_outputs;
mod upload_stages;
mod vault_backups;
#[cfg(any(windows, target_os = "macos"))]
mod windows_version;

use tauri::{Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent};

#[cfg(windows)]
#[tauri::command]
async fn ai_cli_request(
    window: WebviewWindow,
    request: ai_cli_discovery::Request,
) -> Result<serde_json::Value, String> {
    if !matches!(window.label(), "main" | "settings")
        && !window.label().starts_with("session-window-")
    {
        return Err("This window cannot query AI agent integrations".into());
    }
    window.state::<app_lock::AppLock>().require_unlocked()?;
    let catalog = window.path().app_data_dir().ok().map(|path| path.join("sdk-model-catalog.json"));
    ai_cli_discovery::request_with_catalog(
        request,
        &window.app_handle().package_info().version.to_string(),
        catalog.as_deref(),
    ).await
}

#[tauri::command]
fn window_action(window: WebviewWindow, action: &str, title: Option<String>) -> Result<(), String> {
    #[cfg(windows)]
    if action == "renderer-ready" {
        deep_links::renderer_ready(&window);
        if window.label() == "main" {
            plugin_guest::Plugins::renderer_ready(window.app_handle());
        }
    }
    let result = match action {
        "renderer-ready" if !desktop_tray::show_when_renderer_ready(&window) => Ok(()),
        "renderer-ready" => window.show(),
        "minimize" => window.minimize(),
        #[cfg(windows)]
        "enter-pane-fullscreen" => window.set_fullscreen(true),
        #[cfg(windows)]
        "exit-pane-fullscreen" => window.set_fullscreen(false),
        "maximize" if window.is_maximized().unwrap_or(false) => window.unmaximize(),
        "maximize" => window.maximize(),
        "close" => window.close(),
        "focus" => window.set_focus(),
        "drag" => window.start_dragging(),
        "title" => window.set_title(title.as_deref().unwrap_or_default()),
        _ => return Err("Unknown window action".into()),
    };
    // The macOS smoke build has its own bundle ID and data directory. Only
    // acknowledge a mounted main renderer, never a tray or auxiliary WebView.
    #[cfg(all(target_os = "macos", debug_assertions))]
    if action == "renderer-ready"
        && window.label() == "main"
        && window.app_handle().config().identifier == "app.terndock.smoke"
        && result.is_ok()
        && window.is_visible().unwrap_or(false)
    {
        match std::env::var("TERNDOCK_MACOS_SMOKE").as_deref() {
            Ok("1") => {
                tauri::async_runtime::spawn_blocking(move || {
                    if netcatty_macos_login::pasteboard::smoke_test() {
                        eprintln!("TERNDOCK_MACOS_MAIN_RENDERER_READY");
                        window.app_handle().exit(0);
                    } else {
                        eprintln!("TernDock macOS pasteboard smoke failed");
                        window.app_handle().exit(1);
                    }
                });
            }
            Ok("mcp") => external_mcp::smoke::start(window.clone()),
            _ => {}
        }
    }
    result.map_err(|error| error.to_string())
}

#[tauri::command]
fn window_state(window: WebviewWindow, kind: &str) -> Result<bool, String> {
    let result = match kind {
        "maximized" => window.is_maximized(),
        "fullscreen" => window.is_fullscreen(),
        #[cfg(windows)]
        "pane-top-edge" | "pane-top-center" => {
            let player_window = kind == "pane-top-center" && window.label().starts_with("sunshine-");
            if !player_window && !window.is_fullscreen().unwrap_or(false) {
                return Ok(false);
            }
            let hwnd = window.hwnd().map_err(|error| error.to_string())?;
            let scale = window.scale_factor().map_err(|error| error.to_string())?;
            Ok(netcatty_windows_webview::appearance::pointer_at_top(
                hwnd.0 as isize, scale, kind == "pane-top-center",
            ))
        }
        _ => return Err("Unknown window state".into()),
    };
    result.map_err(|error| error.to_string())
}

#[tauri::command]
fn app_info(app: tauri::AppHandle) -> serde_json::Value {
    let package = app.package_info();
    let version = package.version.to_string();
    #[cfg(any(windows, target_os = "macos"))]
    let version = windows_version::display(&version);
    let platform = match std::env::consts::OS {
        "windows" => "win32",
        "macos" => "darwin",
        platform => platform,
    };
    serde_json::json!({
        "name": package.name,
        "version": version,
        "platform": platform,
        "arch": std::env::consts::ARCH,
    })
}

#[tauri::command]
async fn clipboard_text(
    window: WebviewWindow,
    text: Option<String>,
) -> Result<Option<String>, String> {
    let lock = window.state::<app_lock::AppLock>();
    lock.require_unlocked()?;
    let result = clipboard::text(text).await?;
    lock.require_unlocked()?;
    Ok(result)
}

// IronRDP coalesces dirty rectangles with a 16 ms timer. The same renderer
// services MCP actions while minimized, including precise mouse-up events.
// Preserve wry defaults and use identical arguments for the shared profile.
#[cfg(windows)]
const DESKTOP_WEBVIEW_ARGS: &str = concat!(
    "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection ",
    "--autoplay-policy=no-user-gesture-required --disable-background-timer-throttling",
);

fn desktop_window<'a>(
    app: &'a tauri::AppHandle,
    label: &str,
    route: &str,
) -> WebviewWindowBuilder<'a, tauri::Wry, tauri::AppHandle> {
    let media_origin = app
        .state::<remote_desktop::recordings::Recordings>()
        .origin();
    let links = app.clone();
    #[cfg(target_os = "macos")]
    let native_av1 = deskferry_stream::macos::supports_av1();
    #[cfg(not(target_os = "macos"))]
    let native_av1 = false;
    #[cfg(target_os = "macos")]
    let finder_links = sunshine::launch::finder::extension(app).is_some();
    #[cfg(not(target_os = "macos"))]
    let finder_links = false;
    #[cfg(windows)]
    let plugin_host_available = app.try_state::<plugin_guest::Plugins>().is_some();
    #[cfg(not(windows))]
    let plugin_host_available = false;
    #[cfg(windows)]
    let windows_build = serde_json::json!(netcatty_windows_webview::desktop::build_number());
    #[cfg(not(windows))]
    let windows_build = serde_json::Value::Null;
    #[cfg(windows)]
    let double_click = serde_json::json!(netcatty_windows_webview::desktop::double_click_metrics());
    #[cfg(not(windows))]
    let double_click = serde_json::Value::Null;
    #[cfg(any(windows, target_os = "macos"))]
    let catty_native_reviews = serde_json::json!(external_mcp::catty_vault_review_tools()
        .into_iter().chain(ai_capabilities::sftp_actions::review_tools())
        .chain(["session_reconnect", "session_recover", "host_open"]).collect::<Vec<_>>());
    #[cfg(not(any(windows, target_os = "macos")))]
    let catty_native_reviews = serde_json::json!([]);
    let builder = WebviewWindowBuilder::new(app, label, WebviewUrl::App(route.into()))
        .decorations(cfg!(target_os = "macos"));
    #[cfg(windows)]
    let builder = builder.additional_browser_args(DESKTOP_WEBVIEW_ARGS);
    #[cfg(all(target_os = "macos", debug_assertions))]
    let builder = external_mcp::smoke::isolate_webview(app, builder);
    // WKWebView can suspend timers after minimization. Keep terminal output,
    // remote frames and MCP responses live only in session-bearing WebViews.
    // Wry checks for macOS 14+ before setting the WebKit scheduling policy.
    #[cfg(target_os = "macos")]
    let builder = if desktop_tray::is_session_window(label) {
        builder.background_throttling(tauri::utils::config::BackgroundThrottlingPolicy::Disabled)
    } else {
        builder
    };
    // The standalone player supplies its own floating controls. Do not
    // install AppKit's overlay title bar on its borderless video surface.
    #[cfg(target_os = "macos")]
    let builder = if matches!(route, "index.html#/tray" | "index.html#/sunshine") {
        builder
    } else {
        builder
            .title_bar_style(tauri::TitleBarStyle::Overlay)
            .hidden_title(true)
            .traffic_light_position(tauri::LogicalPosition::new(12.0, 12.0))
    };
    builder
        .disable_drag_drop_handler()
        // Local UI uses native fonts, notifications, file dialogs and clipboard.
        // Never silently grant a browser permission to an embedded frame.
        .on_permission_request(|_, kind| {
            use tauri::webview::{PermissionKind, PermissionResponse};
            match kind {
                PermissionKind::Autoplay | PermissionKind::PointerLock => PermissionResponse::Default,
                _ => PermissionResponse::Deny,
            }
        })
        .on_navigation(|url| {
            (url.scheme() == "tauri" && url.host_str() == Some("localhost"))
                || (matches!(url.scheme(), "https" | "http")
                    && url.host_str() == Some("tauri.localhost")
                    && url.port().is_none())
        })
        .on_new_window(move |url, features| {
            external_links::open_from_webview(links.clone(), url, features)
        })
        .on_web_resource_request(move |_, response| {
            if response
                .headers()
                .get(tauri::http::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("text/html"))
                && let Some(html) =
                    remote_desktop::recordings::allow_media_source(response.body(), &media_origin)
            {
                *response.body_mut() = html.into();
            }
        })
        .initialization_script(format!(
            "const netcattyFinderLinks = {finder_links};\nconst netcattyNativeAv1 = {native_av1};\nconst netcattyPluginHostAvailable = {plugin_host_available};\nconst netcattyWindowsBuild = {windows_build};\nconst netcattyDoubleClick = {double_click};\nconst netcattyCattyNativeReviews = {catty_native_reviews};\n{}",
            include_str!("bridge.js")
        ))
}

#[tauri::command]
async fn settings_window(app: tauri::AppHandle, open: bool) -> Result<(), String> {
    if let Some(window) = app.get_webview_window("settings") {
        if open {
            app.state::<app_lock::AppLock>().require_unlocked()?;
            if window.is_minimized().map_err(|error| error.to_string())? {
                window.unminimize().map_err(|error| error.to_string())?;
            }
            window.show().and_then(|_| window.set_focus())
        } else {
            window.close()
        }
        .map_err(|error| error.to_string())?;
    } else if open {
        app.state::<app_lock::AppLock>().require_unlocked()?;
        desktop_window(&app, "settings", "index.html#/settings")
            .center()
            .title("TernDock Settings")
            .inner_size(980.0, 720.0)
            .min_inner_size(820.0, 360.0)
            .prevent_overflow_with_margin(tauri::LogicalSize::new(16.0, 24.0))
            .build()
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn release_window_services(app: &tauri::AppHandle, label: &str) {
    #[cfg(windows)]
    {
        if let Some(turns) = app.try_state::<ai_cli_discovery::turns::Turns>() {
            turns.cancel(Some(label), None);
        }
    }
    #[cfg(any(windows, target_os = "macos"))]
    {
        if label.starts_with("session-window-") {
            external_mcp::remove_peer(app, label);
        }
        if let Some(scopes) = app.try_state::<ai_capabilities::ChatScopes>() {
            scopes.clear_window(label);
        }
        if let Some(commands) = app.try_state::<ai_capabilities::commands::Commands>() {
            commands.cancel_window(Some(label));
        }
    }
    app.state::<remote_desktop::RemoteDesktops>()
        .close_window(label);
    app.state::<ssh::monitor::Monitors>().remove_window(label);
    app.state::<ssh::port_forward::PortForwards>()
        .remove_window(label);
    app.state::<ssh::SshSessions>().close_window(label);
    app.state::<local_files::tree::LocalTreeScans>()
        .cancel_window(label);
    app.state::<ssh::sftp::transfers::Transfers>()
        .cancel_window(label);
    app.state::<ssh::sftp::transfers::packed::PackedDownloads>()
        .remove_window(label);
    app.state::<ssh::sftp::SftpSessions>().remove_window(label);
    app.state::<session_logs::live::LiveLogs>()
        .remove_window(label);
    app.state::<terminal::Terminals>().close_window(label);
    app.state::<stream_terminal::StreamSessions>()
        .close_window(label);
    terminal_popup::close_children(app, label);
}

fn desktop_context() -> tauri::Context<tauri::Wry> {
    tauri::generate_context!()
}

fn create_main_window(app: &tauri::AppHandle, start_hidden: bool) -> tauri::Result<()> {
    let locked = app.state::<app_lock::AppLock>().require_unlocked().is_err();
    let window = desktop_window(app, "main", "index.html")
        .center()
        .title("TernDock")
        .inner_size(1400.0, 900.0)
        .min_inner_size(960.0, 480.0)
        .prevent_overflow()
        .visible(!start_hidden)
        .content_protected(locked)
        .build()?;
    let app_handle = app.clone();
    #[cfg(windows)]
    auto_update::schedule(app_handle.clone(), std::time::Duration::from_secs(5));
    window.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            if desktop_tray::hide_on_close(&app_handle) {
                return;
            }
            log_shutdown::close_after_log_shutdown(app_handle.clone(), "main".into());
        }
        WindowEvent::Destroyed => {
            #[cfg(target_os = "macos")]
            mac_native_plugins::stop_all(&app_handle);
            #[cfg(windows)]
            {
                deep_links::renderer_destroyed(&app_handle);
                plugin_guest::Plugins::close_windows(&app_handle);
            }
            global_shortcut::remove_after_main_close(&app_handle);
            desktop_tray::main_destroyed(&app_handle);
            release_window_services(&app_handle, "main");
            if let Some(settings) = app_handle.get_webview_window("settings") {
                let _ = settings.close();
            }
        }
        _ => {}
    });
    Ok(())
}

fn main() {
    #[cfg(windows)]
    if let Some(code) = clipboard::bootstrap_reader() {
        std::process::exit(code);
    }
    #[cfg(any(windows, target_os = "macos"))]
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(code) = external_mcp::bootstrap() {
        std::process::exit(code);
    }
    #[cfg(windows)]
    if let Some(code) = remote_editor::proxy::bootstrap() {
        std::process::exit(code);
    }
    #[cfg(windows)]
    if let Some(code) = ssh::keygen::fido::bootstrap_helper() {
        std::process::exit(code);
    }
    if let Some(code) = ssh::et::bootstrap_helper() {
        std::process::exit(code);
    }
    let context = desktop_context();
    #[cfg(all(windows, debug_assertions))]
    let context = {
        let mut context = context;
        if let Some(path) =
            std::env::var_os("NETCATTY_TEST_APP_DATA_DIR").filter(|path| !path.is_empty())
        {
            context.config_mut().app.app_directories_override = Some(
                tauri::utils::config::AppDirectoriesOverride::Root(path.into()),
            );
        }
        context
    };
    let builder = tauri::Builder::default();
    #[cfg(target_os = "macos")]
    let builder = builder.menu(desktop_tray::macos_menu);
    #[cfg(any(windows, target_os = "macos"))]
    let builder = builder.manage(sunshine::Streams::default());
    #[cfg(windows)]
    let builder = builder
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(appearance::Appearance::default())
        .manage(local_file_drag::LocalFileDrags::default())
        .manage(ssh::keygen::fido::Prompts::default())
        .manage(auto_update::AutoUpdate::default())
        .manage(remote_editor::bridge::Bridge::default());
    builder
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            #[cfg(windows)]
            deep_links::receive_secondary(app, &args, &_cwd);
            #[cfg(windows)]
            sunshine::launch::receive(app, &args);
            if !args
                .iter()
                .skip(1)
                .any(|arg| {
                    #[cfg(windows)]
                    if arg == auto_launch::HOST_ARG { return true; }
                    arg == auto_launch::HIDDEN_ARG
                })
            {
                let _ = desktop_tray::reveal_main(app);
            }
        }))
        .plugin(tauri_plugin_dialog::init())
        .on_menu_event(desktop_tray::menu_event)
        .on_page_load(|_webview, _page| {
            #[cfg(target_os = "macos")]
            if matches!(_page.event(), tauri::webview::PageLoadEvent::Started) && _webview.label() == "main" {
                sunshine::close_owner(_webview.app_handle(), "main");
            }
            #[cfg(windows)]
            match _page.event() {
                tauri::webview::PageLoadEvent::Finished => appearance::window_loaded(_webview),
                tauri::webview::PageLoadEvent::Started => {
                    if let Some(window) = _webview.app_handle().get_webview_window(_webview.label()) {
                        remote_desktop::keyboard::release(&window);
                    }
                    plugin_guest::Plugins::close_owner(_webview.app_handle(), _webview.label(), plugin_guest::OwnerExit::PageLoad);
                    if _webview.label() == "main" {
                        sunshine::close_owner(_webview.app_handle(), "main");
                        deep_links::renderer_destroyed(_webview.app_handle());
                    }
                    if let Some(catalog) = _webview.try_state::<plugin_catalog::PluginCatalog>() {
                        catalog.close_owner(_webview.label());
                    }
                }
            }
        })
        .on_window_event(|window, event| {
            #[cfg(windows)]
            if let WindowEvent::ThemeChanged(theme) = event {
                appearance::theme_changed(window, *theme);
            }
            #[cfg(any(windows, target_os = "macos"))]
            if matches!(event, WindowEvent::Focused(true)) {
                external_mcp::ApprovalAttention::focus_gained(window.app_handle());
            }
            #[cfg(windows)]
            if matches!(event, WindowEvent::Focused(false))
                && let Some(window) = window.get_webview_window(window.label())
            {
                remote_desktop::keyboard::release(&window);
            }
            if matches!(event, WindowEvent::Destroyed) {
                #[cfg(windows)]
                plugin_guest::Plugins::close_owner(window.app_handle(), window.label(), plugin_guest::OwnerExit::Destroyed);
                #[cfg(windows)]
                window
                    .state::<local_file_drag::LocalFileDrags>()
                    .cancel_window(window.label());
                #[cfg(windows)]
                if let Some(catalog) = window.try_state::<plugin_catalog::PluginCatalog>() {
                    catalog.close_owner(window.label());
                }
                window
                    .state::<upload_stages::UploadStages>()
                    .close_window(window.label());
                #[cfg(windows)]
                window
                    .state::<ssh::keygen::fido::Prompts>()
                    .cancel_window(window.label());
                window
                    .state::<ssh::sftp::external_edits::ExternalEdits>()
                    .release(window.label(), None);
                window
                    .state::<scripts::ScriptRecordings>()
                    .close_window(window.label());
                window
                    .state::<scripts::runs::ScriptRuns>()
                    .close_window(window.label());
                window
                    .state::<host_browser::panel::Panels>()
                    .close_window(window.label());
                #[cfg(any(windows, target_os = "macos"))]
                sunshine::close_owner(window.app_handle(), window.label());
                window
                    .state::<ai_provider::AiProviderTransport>()
                    .close_window(window.label());
                window
                    .state::<editor_window::EditorWindows>()
                    .window_closed(window.app_handle(), window.label());
                window
                    .state::<remote_desktop::clipboard_files::ClipboardFiles>()
                    .close_window(window.label());
                window
                    .state::<remote_desktop::rdpdr::RedirectedDrives>()
                    .close_window(window.label());
                if let Some(recordings) =
                    window.try_state::<remote_desktop::recordings::Recordings>()
                {
                    recordings.close_window(window.label());
                }
            }
        })
        .manage(terminal::Terminals::default())
        .manage(ssh::SshSessions::default())
        .manage(remote_desktop::RemoteDesktops::default())
        .manage(remote_desktop::clipboard_files::ClipboardFiles::default())
        .manage(remote_desktop::rdpdr::RedirectedDrives::default())
        .manage(session_window::SessionWindows::default())
        .manage(editor_window::EditorWindows::default())
        .manage(host_browser::panel::Panels::default())
        .manage(desktop_tray::DesktopTray::default())
        .manage(global_shortcut::WindowShortcut::default())
        .manage(oauth_callback::OAuthCallback::default())
        .manage(http_network_proxy::NetworkProxy::default())
        .manage(ai_provider::AiProviderTransport::default())
        .manage(chat_files::ChatBackups::default())
        .manage(cloud_sync::github::Requests::default())
        .manage(cloud_sync::password::SessionPassword::default())
        .manage(vault_backups::VaultBackups::default())
        .manage(scripts::ScriptRecordings::default())
        .manage(scripts::runs::ScriptRuns::default())
        .manage(remote_desktop::system_client::SystemClients::default())
        .manage(ssh::port_forward::PortForwards::default())
        .manage(ssh::monitor::Monitors::default())
        .manage(stream_terminal::StreamSessions::default())
        .manage(ssh::sftp::SftpSessions::default())
        .manage(ssh::sftp::external_edits::ExternalEdits::default())
        .manage(ssh::sftp::transfers::Transfers::default())
        .manage(ssh::sftp::transfers::compressed::CompressedUploads::default())
        .manage(ssh::sftp::transfers::packed::PackedDownloads::default())
        .manage(local_files::tree::LocalTreeScans::default())
        .manage(session_logs::LogExports::default())
        .manage(session_logs::live::LiveLogs::default())
        .manage(log_shutdown::PendingLogShutdown::default())
        .manage(terminal_popup::TerminalPopups::default())
        .manage(upload_stages::UploadStages::default())
        .manage(tool_outputs::ToolOutputs::default())
        .invoke_handler(external_links::deny_browser_invokes(
            tauri::generate_handler![
                desktop_tray::tray_preferences,
                auto_launch::auto_launch,
                global_shortcut::register_window_shortcut,
                global_shortcut::window_shortcut_status,
                desktop_tray::tray_update_menu,
                desktop_tray::tray_panel,
                window_action,
                #[cfg(windows)]
                desktop_zoom::desktop_zoom,
                window_state,
                app_info,
                #[cfg(windows)]
                remote_editor::detect_remote_editors,
                #[cfg(windows)]
                remote_editor::open_remote_editor,
                #[cfg(windows)]
                remote_editor::bridge::remote_editor_bridge_status,
                #[cfg(windows)]
                remote_editor::bridge::install_remote_editor_bridge,
                #[cfg(windows)]
                remote_editor::bridge::remove_remote_editor_bridge,
                external_links::open_external_link,
                http_network_proxy::get_http_network_proxy,
                http_network_proxy::set_http_network_proxy,
                ai_provider::ai_sync_providers,
                ai_provider::ai_sync_web_search,
                ai_provider::ai_allowlist_add_host,
                ai_provider::ai_fetch,
                #[cfg(any(windows, target_os = "macos"))]
                external_mcp::external_mcp,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::ai_capability,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::commands::ai_exec_terminal,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::commands::ai_terminal_control,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::update_ai_scope,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::update_ai_live_sessions,
                #[cfg(any(windows, target_os = "macos"))]
                ai_capabilities::update_ai_attachments,
                ai_provider::ai_chat_stream,
                ai_provider::ai_chat_cancel,
                ai_privacy::ai_privacy,
                ai_skills::ai_skills,
                chat_files::ai_sessions_backup,
                chat_files::ai_chat_save_text_file,
                fonts::system_font_families,
                fonts::terminal_ligature_font,
                clipboard::clipboard_data,
                clipboard::clipboard_image_png,
                #[cfg(target_os = "macos")]
                clipboard::clipboard_for_sync,
                ssh::auth::totp::preview_totp,
                #[cfg(windows)]
                ssh::auth::totp::scan_totp_screen,
                crash_logs::crash_log,
                desktop_settings::settings_changed,
                #[cfg(target_os = "macos")]
                desktop_settings::set_window_theme,
                #[cfg(any(windows, target_os = "macos"))]
                desktop_settings::get_system_info,
                #[cfg(any(windows, target_os = "macos"))]
                desktop_settings::confirm_close_busy,
                oauth_callback::oauth_prepare,
                oauth_callback::oauth_await,
                oauth_callback::oauth_cancel,
                host_browser::bookmarks::get_host_browser_bookmarks,
                host_browser::bookmarks::apply_host_browser_bookmarks,
                host_browser::bookmarks::list_host_browser_panel_bookmarks,
                host_browser::bookmarks::save_host_browser_panel_bookmark,
                host_browser::bookmarks::remove_host_browser_panel_bookmark,
                host_browser::downloads::list_host_browser_panel_downloads,
                host_browser::downloads::command_host_browser_panel_download,
                host_browser::panel::open_host_browser,
                host_browser::panel::open_host_browser_url,
                host_browser::panel::get_host_browser_panel_state,
                host_browser::panel::focus_host_browser,
                host_browser::panel::set_host_browser_panel_layout,
                host_browser::panel::command_host_browser_panel,
                host_browser::panel::close_host_browser_panel,
                host_browser::panel::request_host_browser_panel,
                cloud_sync::google::google_drive,
                cloud_sync::onedrive::onedrive,
                cloud_sync::github::github_sync,
                cloud_sync::webdav::webdav_sync,
                cloud_sync::s3::s3_sync,
                cloud_sync::password::cloud_sync_session_password,
                terminal_popup::open_terminal_popup,
                terminal_popup::terminal_popup_config,
                terminal_popup::close_terminal_popup,
                terminal_popup::handoff::terminal_handoff,
                terminal_popup::handoff::terminal_rebind,
                terminal_popup::handoff::terminal_snapshot_reply,
                remote_desktop::start_remote_desktop,
                remote_desktop::stop_remote_desktop,
                remote_desktop::remote_desktop_certificate,
                remote_desktop::remote_desktop_displays,
                #[cfg(target_os = "macos")]
                remote_desktop::remote_input_delay,
                #[cfg(windows)]
                remote_desktop::keyboard::set_remote_desktop_keyboard_grab,
                remote_desktop::clipboard_files::save_remote_clipboard_file,
                remote_desktop::rdpdr::rdpdr_pick_folder,
                remote_desktop::rdpdr::rdpdr_register_drives,
                remote_desktop::rdpdr::rdpdr_op,
                remote_desktop::rdpdr::rdpdr_cleanup,
                remote_desktop::recordings::recordings_operation,
                remote_desktop::recordings::recording_export,
                session_window::open_session_window,
                session_window::session_window_payload,
                session_window::session_window_delivered,
                editor_window::open_editor_window,
                editor_window::editor_window_ready,
                editor_window::editor_window_reply,
                editor_window::focus_editor_window,
                editor_window::close_editor_window_tabs,
                editor_window::save_editor_window_tab,
                editor_window::dock_editor_window_tab,
                editor_window::editor_window_dirty,
                editor_window::editor_window_tabs_closed,
                editor_window::editor_window_remap,
                remote_desktop::probe::test_remote_desktop,
                remote_desktop::probe::cancel_remote_desktop_test,
                remote_desktop::system_client::open_system_remote_desktop,
                remote_desktop::system_client::stop_system_remote_desktop_tunnel,
                clipboard_text,
                settings_window,
                app_lock::app_lock,
                #[cfg(any(windows, target_os = "macos"))]
                sunshine::sunshine,
                archive::extract_local_archive,
                credentials::credentials_available,
                #[cfg(windows)]
                auto_update::auto_update,
                #[cfg(windows)]
                deep_links::launch_preferences,
                #[cfg(windows)]
                appearance::set_appearance,
                #[cfg(windows)]
                appearance::show_notification,
                #[cfg(target_os = "macos")]
                notifications::macos::show_notification,
                #[cfg(windows)]
                ai_cli_request,
                #[cfg(windows)]
                ai_cli_discovery::turns::sdk_agent_start,
                #[cfg(windows)]
                ai_cli_discovery::turns::sdk_agent_control,
                #[cfg(windows)]
                ai_cli_discovery::turns::forms::sdk_agent_elicitation,
                #[cfg(windows)]
                ai_cli_discovery::codex_login::codex_login,
                #[cfg(windows)]
                local_file_drag::start_local_file_drag,
                #[cfg(windows)]
                local_file_drag::cancel_local_file_drag,
                #[cfg(windows)]
                terminal::local_session_pwd,
                #[cfg(any(windows, target_os = "macos"))]
                terminal::pty_get_child_processes,
                ssh::session_pwd::session_pwd,
                ssh::remote_history::read_remote_history,
                ssh::directory_completion::autocomplete_remote_dir,
                directory_completion::autocomplete_local_dir,
                #[cfg(windows)]
                terminal::read_local_session_directory,
                #[cfg(windows)]
                plugin_guest::plugins_request,
                #[cfg(target_os = "macos")]
                mac_native_plugins::plugins_request,
                #[cfg(target_os = "macos")]
                mac_native_plugins::host::native_host,
                #[cfg(windows)]
                plugin_guest::native::integrated::native_host,
                #[cfg(windows)]
                plugin_guest::native::integrated::consent::native_host_consent,
                #[cfg(windows)]
                plugin_guest::native::lan::native_lan,
                #[cfg(target_os = "macos")]
                mac_native_plugins::lan::native_lan,
                #[cfg(windows)]
                plugin_guest::native::driver::stage_display_driver,
                #[cfg(any(windows, target_os = "macos"))]
                device_checks::check_local_device,
                #[cfg(any(windows, target_os = "macos"))]
                device_checks::control_local_check,
                #[cfg(windows)]
                plugin_guest::commit_plugin_host_stream,
                #[cfg(windows)]
                plugin_guest::plugin_catalog_request,
                #[cfg(windows)]
                plugin_guest::connections::start_plugin_connection,
                #[cfg(windows)]
                plugin_guest::connections::write_plugin_connection,
                #[cfg(windows)]
                plugin_guest::connections::control_plugin_connection,
                #[cfg(windows)]
                ssh::keygen::fido::respond_fido_prompt,
                credentials::credentials_field,
                vault_backups::vault_backup,
                scripts::script_recording,
                scripts::runs::script_run,
                scripts::runs::script_control,
                ssh::keygen::generate_key_pair,
                temp_dirs::temp_directory,
                upload_stages::upload_stage,
                tool_outputs::tool_output,
                ssh::sftp::external_edits::download_sftp_edit,
                ssh::sftp::external_edits::sftp_editor_watch,
                dialogs::select_path,
                open_file::select_application,
                open_file::open_file,
                open_file::open_path,
                session_logs::choose_session_log_export,
                session_logs::write_session_log_export,
                session_logs::auto_save_session_log,
                session_logs::session_logs_directory,
                session_logs::live::choose_live_log,
                session_logs::live::start_live_log,
                session_logs::live::update_live_log,
                session_logs::live::locate_live_log,
                session_logs::live::forget_live_log,
                log_shutdown::session_logs_finalized,
                local_files::operate_local_files,
                local_files::read_local_file,
                local_files::tree::list_local_tree,
                local_files::tree::cancel_local_tree_scan,
                shell::default_shell,
                shell::discover_shells,
                shell::validate_path,
                ssh::start_ssh,
                ssh::diagnostics::ssh_debug_log_info,
                ssh::diagnostics::open_ssh_debug_log_dir,
                ssh::one_off::export_ssh_key,
                terminal::zmodem::start_zmodem_upload,
                terminal::zmodem::cancel_zmodem,
                terminal::zmodem::respond_zmodem_overwrite,
                ssh::mosh::start_mosh,
                ssh::et::start_et,
                ssh::test_ssh_connection,
                ssh::cancel_ssh_test,
                ssh::metrics::ssh_remote_info,
                ssh::metrics::ssh_server_stats,
                ssh::metrics::ssh_distro_info,
                ssh::monitor::monitor_update,
                ssh::monitor::monitor_snapshot,
                ssh::monitor::monitor_stop_all,
                ssh::monitor::monitor_retry,
                ssh::system::system_operation,
                ssh::port_forward::start_port_forward,
                ssh::port_forward::watch_port_forwards,
                ssh::port_forward::port_forward_snapshot,
                ssh::port_forward::list_port_forwards,
                ssh::port_forward::port_forward_status,
                ssh::port_forward::stop_port_forward,
                ssh::port_forward::stop_port_forwards,
                ssh::agent::check_ssh_agent,
                ssh::agent::get_default_keys,
                ssh::respond_host_key,
                ssh::auth::keyboard::respond_keyboard_interactive,
                ssh::auth::keys::respond_passphrase,
                ssh::sftp::open_sftp,
                ssh::sftp::open_sftp_for_session,
                ssh::sftp::close_sftp,
                ssh::sftp::retain_sftp_transfer_session,
                ssh::sftp::release_sftp_transfer_session,
                ssh::sftp::operate_sftp,
                ssh::sftp::archive::create_sftp_archive,
                ssh::sftp::archive::extract_sftp_archive,
                ssh::sftp::transfers::start_transfer,
                ssh::sftp::transfers::same_host::same_host_copy_directory,
                ssh::sftp::transfers::compressed::check_compressed_upload_support,
                ssh::sftp::transfers::compressed::start_compressed_upload,
                ssh::sftp::transfers::compressed::pause_compressed_upload,
                ssh::sftp::transfers::compressed::resume_compressed_upload,
                ssh::sftp::transfers::compressed::cancel_compressed_upload,
                ssh::sftp::transfers::packed::register_packed_download,
                ssh::sftp::transfers::packed::finish_packed_download,
                ssh::sftp::transfers::packed::list_active_packed_downloads,
                ssh::sftp::transfers::packed::cancel_packed_download,
                ssh::sftp::transfers::packed::download_packed_sftp,
                ssh::sftp::transfers::cancel_transfer,
                ssh::sftp::transfers::control::pause_transfer,
                ssh::sftp::transfers::control::resume_transfer,
                ssh::sftp::transfers::staging::cleanup_transfer_artifacts,
                ssh::sftp::transfers::clear_pending_transfer_cancel,
                ssh::sftp::transfers::prioritize_transfer,
                ssh::sftp::transfers::set_global_transfer_concurrency,
                terminal::start_local,
                terminal::write_local,
                terminal::resize_local,
                #[cfg(windows)]
                terminal::clear_pty_screen,
                terminal::flow::flow_local,
                terminal::flow::ack_local,
                terminal::flow::pause_terminal_and_wait,
                terminal::flow::acquire_terminal_pause,
                terminal::flow::wait_terminal_pause,
                terminal::flow::release_terminal_pause,
                terminal::flow::respond_terminal_drain,
                terminal::close_local,
                stream_terminal::start_telnet,
                stream_terminal::serial::start_serial,
                stream_terminal::serial::list_serial_ports,
                stream_terminal::serial::send_serial_ymodem,
                stream_terminal::serial::receive_serial_ymodem,
                stream_terminal::write_stream,
                stream_terminal::telnet_echo,
                stream_terminal::stream_input,
                stream_terminal::stream_encoding,
            ],
        ))
        .setup(|app| {
            app.manage(ai_privacy::AiPrivacy::start(app.handle()));
            app.manage(crash_logs::CrashLogs::start(app.path().app_data_dir()?, app.package_info().version.to_string()));
            global_shortcut::initialize(app.handle());
            let lock_path = app.path().app_data_dir()?.join("app-lock-settings.json");
            let lock = app_lock::AppLock::load(lock_path)?;
            let locked = lock.require_unlocked().is_err();
            app.manage(lock);
            #[cfg(target_os = "macos")]
            notifications::macos::install(app.handle());
            app.manage(temp_dirs::TempDirs::load(
                app.path().app_cache_dir()?.join("TernDock"),
                app.path().app_data_dir()?.join("temp-dir-pref.json"),
            ));
            tool_outputs::cleanup_later(app.handle().clone());
            app.manage(host_browser::bookmarks::Bookmarks::load(
                app.path()
                    .app_data_dir()?
                    .join("host-browser-bookmarks.json"),
            ));
            app.manage(host_browser::site_icons::SiteIcons::load(
                app.path()
                    .app_data_dir()?
                    .join("host-browser-site-icons.json"),
            ));
            app.manage(host_browser::downloads::Downloads::load(
                app.path()
                    .app_data_dir()?
                    .join("host-browser-downloads.json"),
            ));
            desktop_tray::lock_changed(app.handle(), locked);
            app.manage(remote_desktop::recordings::Recordings::start(
                app.handle().clone(),
                app.path().app_data_dir()?.join("recordings"),
            )?);
            app_lock::synchronize(app.handle().clone());
            #[cfg(windows)]
            let launching_host = auto_launch::launched_for_host();
            #[cfg(not(windows))]
            let launching_host = false;
            let login_start = launching_host || auto_launch::launched_hidden();
            let start_hidden = login_start && desktop_tray::pin_for_hidden_start(app.handle());
            #[cfg(windows)]
            {
                app.manage(ai_cli_discovery::codex_login::Logins::default());
                app.manage(ai_cli_discovery::turns::Turns::default());
            }
            #[cfg(any(windows, target_os = "macos"))]
            {
                app.manage(external_mcp::ExternalMcp::default());
                app.manage(external_mcp::ApprovalAttention::default());
                app.manage(external_mcp::CattyApprovals::default());
                app.manage(ai_capabilities::ChatScopes::default());
                app.manage(ai_capabilities::commands::Commands::default());
            }
            #[cfg(windows)]
            {
                app.manage(deep_links::LaunchIntents::load(app.handle())?);
                sunshine::launch::receive(app.handle(), &std::env::args_os().filter_map(|s|s.into_string().ok()).collect::<Vec<_>>());
                match plugin_guest::Plugins::load(app.handle()) {
                    Ok(host) => {
                        app.manage(host);
                    }
                    Err(error) => eprintln!("Plugin host could not load: {error}"),
                }
                let directory = app.path().app_data_dir()?.join("plugins");
                match plugin_catalog::PluginCatalog::open(directory) {
                    Ok(catalog) => {
                        app.manage(catalog);
                    }
                    Err(error) => eprintln!("Plugin catalog could not load: {error}"),
                }
            }
            #[cfg(target_os = "macos")]
            match mac_native_plugins::MacNativePlugins::load(app.handle()) {
                Ok(host) => {
                    app.manage(host);
                }
                Err(error) => eprintln!("Desktop extension store could not load: {error}"),
            }
            #[cfg(windows)]
            if login_start {
                use auto_launch::StartMode;
                let id = &app.config().identifier;
                let active = auto_launch::host_launch(id, None).unwrap_or(false)
                    && app.try_state::<plugin_guest::Plugins>().is_some_and(|p| p.has_host_binding());
                let mode = auto_launch::start_mode(launching_host, auto_launch::also_launch_desktop(id), active);
                match mode {
                    StartMode::Ignore => {
                        app.handle().exit(0);
                        return Ok(());
                    }
                    StartMode::Host | StartMode::Both => {
                        let deferred = mode == StartMode::Host && start_hidden;
                        if deferred { desktop_tray::defer_main(app.handle(), locked); }
                        plugin_guest::Plugins::start_background_host(app.handle());
                        if deferred { return Ok(()); }
                    }
                    StartMode::Desktop => {}
                }
            }
            create_main_window(app.handle(), start_hidden)?;
            Ok(())
        })
        .build(context)
        .expect("could not start the TernDock desktop host")
        .run(|app, event| {
            // Closing the last consent dialog must not terminate a tray-only
            // Host. Explicit Quit and OS shutdown always take precedence.
            #[cfg(windows)]
            if let tauri::RunEvent::ExitRequested { code: None, ref api, .. } = event
                && desktop_tray::main_deferred(app) {
                api.prevent_exit();
            }
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Opened { ref urls } = event {
                sunshine::launch::finder::receive(app, urls);
            }
            #[cfg(target_os = "macos")]
            if matches!(event, tauri::RunEvent::Reopen { .. }) {
                let _ = desktop_tray::reveal_main(app);
            }
            if matches!(event, tauri::RunEvent::Exit) {
                #[cfg(any(windows, target_os = "macos"))]
                sunshine::shutdown(app);
                #[cfg(windows)]
                app.state::<remote_editor::bridge::Bridge>().stop();
                #[cfg(windows)]
                app.state::<ai_cli_discovery::codex_login::Logins>().cancel_all();
                #[cfg(windows)]
                app.state::<ai_cli_discovery::turns::Turns>().cancel(None, None);
                #[cfg(any(windows, target_os = "macos"))]
                app.state::<external_mcp::ExternalMcp>().stop();
                app.state::<oauth_callback::OAuthCallback>().shutdown();
                app.state::<remote_desktop::recordings::Recordings>()
                    .shutdown();
                app.state::<ssh::monitor::Monitors>().stop_all();
                app.state::<remote_desktop::system_client::SystemClients>()
                    .close();
                app.state::<ssh::port_forward::PortForwards>().close_all();
            }
        });
}
