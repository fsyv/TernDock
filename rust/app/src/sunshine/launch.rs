use super::{Streams, Value, field, json, native};
use std::{collections::VecDeque, net::IpAddr, sync::Mutex};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

// The main window may still be mounting or waiting for a vault unlock.
static PENDING: Mutex<VecDeque<String>> = Mutex::new(VecDeque::new());

#[cfg(target_os = "macos")]
pub(crate) mod finder;

#[cfg(windows)]
pub(crate) fn receive(app: &AppHandle, args: &[String]) {
    let Some(key) = args.get(1).and_then(|s| s.strip_prefix("--td-application="))
        .filter(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())) else {return};
    enqueue(app, key);
}

fn enqueue(app: &AppHandle, key: &str) {
    let mut queue = PENDING.lock().unwrap();
    if !queue.iter().any(|item| item == key) && queue.len() < 64 {
        queue.push_back(key.to_owned());
    }
    drop(queue);
    let _ = app.emit_to("main", "terndock:app-launch", ());
}

pub(super) fn take() -> Value {
    json!(PENDING.lock().unwrap().pop_front())
}

fn filename_part(value: &str, limit: usize) -> String {
    value.chars()
        .filter(|c| c.is_alphanumeric() || " -_().".contains(*c))
        .take(limit)
        .collect::<String>()
        .trim_matches([' ', '.'])
        .to_owned()
}

pub(super) async fn create(window: &WebviewWindow, input: &Value) -> Result<Value, String> {
    let state = window.state::<Streams>();
    let session = state.sessions.lock().unwrap()
        .get(field(input, "sessionId")?).cloned().ok_or("连接已结束")?;
    let name = {
        let view = session.view.lock().unwrap();
        if (window.label() != view.owner && window.label() != session.root)
            || view.input["nativePluginId"] != "terndock.remote"
            || !input["peer"].is_string()
            || view.adapter_grant.as_ref().is_none_or(|g| g["peerId"] != input["peer"])
        {
            return Err("请重新核对设备".into());
        }
        let item = native::surfaces::openable(&view, field(input, "id")?)
            .filter(|s| s["kind"] == "app" && s["title"] == input["title"])
            .ok_or("请重新核对应用")?;
        let app = filename_part(field(item, "title")?, 56);
        let app = if app.is_empty() { "App" } else { app.as_str() };
        // Use the local session label, never a name supplied by a remote window.
        let host = view.input["label"].as_str().map(str::trim)
            .filter(|label| label.parse::<IpAddr>().is_err())
            .map(|label| filename_part(label, 32))
            .unwrap_or_default();
        if host.is_empty() || host == app || host == "TD Remote" {
            format!("{app} · TernDock")
        } else {
            format!("{app} · {host} · TernDock")
        }
    };
    let key = field(input, "key")?.to_owned();
    let desktop = window.app_handle().path().desktop_dir().map_err(super::error)?;
    #[cfg(target_os = "macos")]
    let extension = finder::extension(window.app_handle()).ok_or("当前安装包未注册快捷方式。")?;
    let created = tauri::async_runtime::spawn_blocking(move || {
        #[cfg(windows)]
        return netcatty_windows_webview::application_link::ensure(&desktop, &name, &key);
        #[cfg(target_os = "macos")]
        finder::ensure(&desktop, &name, &key, extension)
    }).await.map_err(super::error)?.map_err(super::error)?;
    Ok(json!({ "created": created }))
}
