use netcatty_windows_webview::appearance::{self, ZoomAction};
use serde::Deserialize;
use tauri::WebviewWindow;
use tokio::sync::oneshot;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Request {
    In,
    Out,
    Reset,
}

#[tauri::command]
pub async fn desktop_zoom(window: WebviewWindow, action: Request) -> Result<(), String> {
    if window.label() != "main" && !window.label().starts_with("session-window-") {
        return Err("This window does not have workspace zoom shortcuts".into());
    }
    let action = match action {
        Request::In => ZoomAction::In,
        Request::Out => ZoomAction::Out,
        Request::Reset => ZoomAction::Reset,
    };
    let (reply, result) = oneshot::channel();
    window
        .with_webview(move |view| {
            let _ = reply.send(appearance::adjust_zoom(&view.controller(), action));
        })
        .map_err(|error| error.to_string())?;
    result
        .await
        .map_err(|error| error.to_string())?
        .map_err(|error| error.to_string())
}

pub async fn factor(window: &WebviewWindow) -> f64 {
    let (reply, result) = oneshot::channel();
    if window
        .with_webview(move |view| {
            let _ = reply.send(appearance::zoom_factor(&view.controller()));
        })
        .is_ok()
        && let Ok(Ok(factor)) = result.await
        && factor.is_finite()
        && factor > 0.0
    {
        return factor;
    }
    1.0
}
