use std::sync::mpsc;
use std::time::Duration;

use netcatty_windows_webview::host_browser as windows;
use tauri::Webview;

pub(super) use windows::Shortcut;

pub(super) fn attach(
    view: &Webview,
    shortcut: impl Fn(Shortcut) + Send + 'static,
    favicon: impl Fn(String, Vec<u8>) + Send + 'static,
) -> Result<(), String> {
    let (reply, result) = mpsc::sync_channel(1);
    view.with_webview(move |platform| {
        let controller = platform.controller();
        let subscribed = windows::register_shortcuts(&controller, shortcut);
        // Host administration pages use a separate browser profile, as in the original app.
        let _ = windows::accept_page_certificate_errors(&controller);
        // A legacy runtime can lack ICoreWebView2_15. Navigation and custom
        // icons still work with the native browser on those installations.
        let _ = windows::register_favicons(&controller, favicon);
        let _ = reply.send(subscribed.map_err(|error| error.to_string()));
    })
    .map_err(|error| error.to_string())?;
    result
        .recv_timeout(Duration::from_secs(4))
        .map_err(|error| error.to_string())?
}

pub(super) fn refresh_favicon(
    view: &Webview,
    favicon: impl FnOnce(String, Vec<u8>) + Send + 'static,
) {
    let _ = view.with_webview(move |platform| {
        let _ = windows::refresh_favicon(&platform.controller(), favicon);
    });
}

pub(super) async fn capture(view: &Webview) -> Option<Vec<u8>> {
    let (reply, result) = tokio::sync::oneshot::channel();
    view.with_webview(move |platform| {
        let _ = windows::capture_preview(&platform.controller(), move |buffer| {
            let _ = reply.send(buffer);
        });
    })
    .ok()?;
    tokio::time::timeout(Duration::from_secs(3), result)
        .await
        .ok()?
        .ok()?
}
