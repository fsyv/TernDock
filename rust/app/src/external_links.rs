use std::time::Duration;

use tauri::webview::{NewWindowFeatures, NewWindowResponse, PageLoadEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::watch;
use url::Url;
use uuid::Uuid;

const LOAD_TIMEOUT: Duration = Duration::from_secs(15);
const BROWSER_PREFIX: &str = "external-browser-";

const BROWSER_SHORTCUTS: &str = r#"
  window.addEventListener('keydown', event => {
    if (event.altKey && event.key === 'ArrowLeft') {
      event.preventDefault();
      history.back();
    } else if (event.altKey && event.key === 'ArrowRight') {
      event.preventDefault();
      history.forward();
    } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'r') {
      event.preventDefault();
      location.reload();
    }
  }, true);
"#;

fn is_web_link(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some_and(|host| {
            !matches!(
                host.trim_end_matches('.'),
                "tauri.localhost" | "asset.localhost"
            )
        })
}

fn parse_link(link: &str) -> Result<Url, String> {
    Url::parse(link)
        .ok()
        .filter(is_web_link)
        .ok_or_else(|| "openExternal: invalid URL".into())
}

pub fn deny_browser_invokes(
    handler: impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool,
) -> impl Fn(tauri::ipc::Invoke<tauri::Wry>) -> bool {
    move |invoke| {
        let webview = invoke.message.webview();
        let label = webview.label();
        if label.starts_with(BROWSER_PREFIX)
            || label.starts_with(crate::host_browser::panel::PAGE_PREFIX)
        {
            invoke
                .resolver
                .reject("Browser windows cannot access app commands");
            true
        } else {
            handler(invoke)
        }
    }
}

#[tauri::command]
pub async fn open_external_link(window: WebviewWindow, url: String) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    open_in_browser(window.app_handle().clone(), parse_link(&url)?).await
}

pub fn open_from_webview(
    app: AppHandle,
    url: Url,
    features: NewWindowFeatures,
) -> NewWindowResponse<tauri::Wry> {
    if !is_web_link(&url)
        || app
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()
            .is_err()
    {
        return NewWindowResponse::Deny;
    }
    if (is_authorization_site(&url)
        || app
            .state::<crate::oauth_callback::OAuthCallback>()
            .is_callback_url(&url))
        && let Ok(window) = authorization_popup(&app, features)
    {
        return NewWindowResponse::Create { window };
    }
    tauri::async_runtime::spawn(async move {
        let _ = open_in_browser(app, url).await;
    });
    NewWindowResponse::Deny
}

fn is_authorization_site(url: &Url) -> bool {
    url.scheme() == "https"
        && matches!(
            url.host_str(),
            Some("accounts.google.com" | "login.microsoftonline.com" | "login.live.com")
        )
}

fn authorization_popup(
    app: &AppHandle,
    features: NewWindowFeatures,
) -> tauri::Result<WebviewWindow> {
    let links = app.clone();
    let label = format!("{BROWSER_PREFIX}{}", Uuid::new_v4());
    let builder = WebviewWindowBuilder::new(
        app,
        &label,
        WebviewUrl::External("about:blank".parse().unwrap()),
    );
    #[cfg(windows)]
    let builder = builder.additional_browser_args(crate::DESKTOP_WEBVIEW_ARGS);
    builder
        .on_permission_request(|_, _| tauri::webview::PermissionResponse::Deny)
        .title("TernDock Authorization")
        .inner_size(600.0, 700.0)
        .min_inner_size(420.0, 560.0)
        .window_features(features)
        .on_navigation(|url| url.as_str() == "about:blank" || is_web_link(url))
        .on_new_window(move |url, features| open_from_webview(links.clone(), url, features))
        .build()
}

async fn open_in_browser(app: AppHandle, url: Url) -> Result<(), String> {
    let link = url.to_string();
    match tauri::async_runtime::spawn_blocking(move || open::that_detached(link)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => open_fallback(app, url).await.map_err(|_| error.to_string()),
        Err(error) => Err(error.to_string()),
    }
}

fn browser_bounds(app: &AppHandle) -> (f64, f64, Option<(f64, f64)>) {
    let monitor = app
        .get_webview_window("main")
        .and_then(|window| window.current_monitor().ok().flatten());
    let Some(monitor) = monitor else {
        return (1100.0, 740.0, None);
    };
    let work_area = monitor.work_area();
    let scale = monitor.scale_factor();
    let size = work_area.size.to_logical::<f64>(scale);
    let origin = work_area.position.to_logical::<f64>(scale);
    let width = (size.width * 0.85).round().min(1200.0);
    let height = (size.height * 0.85).round().min(800.0);
    let x = origin.x + (size.width - width) / 2.0;
    let y = origin.y + (size.height - height) / 2.0;
    (width, height, Some((x.round(), y.round())))
}

#[cfg(target_os = "macos")]
pub(crate) fn persistent_webkit_profile() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| {
        std::process::Command::new("/usr/bin/sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .and_then(|output| {
                String::from_utf8_lossy(&output.stdout)
                    .trim()
                    .split('.')
                    .next()?
                    .parse::<u32>()
                    .ok()
            })
            .is_some_and(|major| major >= 14)
    })
}

fn create_browser(
    app: &AppHandle,
    url: Url,
) -> Result<(WebviewWindow, watch::Receiver<bool>), String> {
    #[cfg(not(target_os = "macos"))]
    let profile = {
        let data = app
            .path()
            .app_local_data_dir()
            .map_err(|error| error.to_string())?;
        let profile = data.join("browser-profile");
        std::fs::create_dir_all(&profile).map_err(|error| error.to_string())?;
        profile
    };
    let label = format!("{BROWSER_PREFIX}{}", Uuid::new_v4());
    let title = url.to_string();
    let app_title = title.clone();
    let popups = app.clone();
    let (width, height, position) = browser_bounds(app);
    let (loaded, ready) = watch::channel(false);
    let builder = WebviewWindowBuilder::new(app, &label, WebviewUrl::External(url))
        .on_permission_request(|_, _| tauri::webview::PermissionResponse::Deny)
        .title(title)
        .visible(false)
        .inner_size(width, height)
        .disable_drag_drop_handler()
        .on_navigation(is_web_link)
        .on_new_window(move |url, _| {
            if is_web_link(&url) {
                let app = popups.clone();
                tauri::async_runtime::spawn(async move {
                    let _ = open_fallback(app, url).await;
                });
            }
            NewWindowResponse::Deny
        })
        .on_document_title_changed(move |window, title| {
            let _ = window.set_title(if title.is_empty() { &app_title } else { &title });
        })
        .on_page_load(move |window, page| {
            if page.event() == PageLoadEvent::Finished && is_web_link(page.url()) {
                let loaded = loaded.clone();
                // WebView2 also signals completion for its own network error document.
                let _ = window.eval_with_callback("document.documentURI", move |result| {
                    let committed = serde_json::from_str::<String>(&result)
                        .ok()
                        .and_then(|uri| parse_link(&uri).ok());
                    if committed.is_some() {
                        loaded.send_replace(true);
                    }
                });
            }
        })
        .initialization_script(BROWSER_SHORTCUTS);
    let builder = match position {
        Some((x, y)) => builder.position(x, y),
        None => builder.center(),
    };
    #[cfg(not(target_os = "macos"))]
    let builder = builder.data_directory(profile);
    #[cfg(target_os = "macos")]
    let builder = if persistent_webkit_profile() {
        builder.profile_identifier(*b"TernDockBrowser!")
    } else {
        builder.incognito(true)
    };
    let window = builder.build().map_err(|error| error.to_string())?;
    Ok((window, ready))
}

async fn open_fallback(app: AppHandle, url: Url) -> Result<(), String> {
    let (window, mut ready) = create_browser(&app, url)?;
    let result = tokio::time::timeout(LOAD_TIMEOUT, ready.wait_for(|loaded| *loaded)).await;
    let result = if matches!(result, Ok(Ok(_))) {
        window.show().map_err(|error| error.to_string())
    } else {
        Err("Could not load the link in the built-in browser".into())
    };
    if result.is_ok() {
        let _ = window.set_focus();
    } else {
        let _ = window.destroy();
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_opening_accepts_web_urls_and_refuses_local_protocols() {
        assert!(parse_link("https://example.test/a?param=1#anchor").is_ok());
        assert!(parse_link("http://127.0.0.1:7124/oauth/callback").is_ok());
        for invalid in [
            "",
            "mailto:test@example.test",
            "file:///example.txt",
            "tauri://localhost/",
            "http://tauri.localhost./",
            "https://asset.localhost/",
        ] {
            assert!(
                parse_link(invalid).is_err(),
                "Unexpected browser URL {invalid}"
            );
        }
    }
}
