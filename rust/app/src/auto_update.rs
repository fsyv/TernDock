use std::fs;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::{editor_window::EditorWindows, http_network_proxy::NetworkProxy};

#[derive(Default)]
pub(crate) struct AutoUpdate {
    state: Mutex<State>,
    check: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    status: Status,
    update: Option<Update>,
    bytes: Option<Arc<[u8]>>,
    installing: bool,
}

#[derive(Default, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    #[serde(rename = "status")]
    phase: Phase,
    percent: u64,
    error: Option<String>,
    version: Option<String>,
    release_notes: Option<String>,
    release_date: Option<String>,
    is_checking: bool,
}

impl Status {
    fn availability(&self) -> Value {
        json!({
            "available": true,
            "supported": true,
            "version": self.version,
            "releaseNotes": self.release_notes,
            "releaseDate": self.release_date,
            "downloading": self.phase == Phase::Downloading,
            "ready": self.phase == Phase::Ready,
        })
    }
}

#[derive(Default, Clone, Copy, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Phase {
    #[default]
    Idle,
    Available,
    Downloading,
    Ready,
    Error,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum Request {
    Check,
    Download,
    Install,
    Status,
    GetPreference,
    SetPreference { enabled: bool },
}

#[tauri::command]
pub(crate) async fn auto_update(window: WebviewWindow, request: Request) -> Result<Value, String> {
    let app = window.app_handle();
    match request {
        Request::Check => Ok(check(app).await),
        Request::Download => Ok(download(app).await),
        Request::Install => Ok(install(app).await),
        Request::Status => Ok(json!(app.state::<AutoUpdate>().state.lock().unwrap().status)),
        Request::GetPreference => Ok(json!({ "enabled": enabled(app) })),
        Request::SetPreference { enabled } => {
            write_preference(app, enabled)?;
            if enabled {
                schedule(app.clone(), Duration::from_secs(2));
            }
            Ok(json!({ "enabled": enabled }))
        }
    }
}

pub(crate) fn schedule(app: AppHandle, delay: Duration) {
    if configured(&app).is_none() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(delay).await;
        if enabled(&app) {
            check(&app).await;
        }
    });
}

fn configured(app: &AppHandle) -> Option<url::Url> {
    let update = app.config().plugins.0.get("updater")?;
    if update["pubkey"].as_str()?.trim().is_empty() {
        return None;
    }
    update["endpoints"]
        .as_array()?
        .iter()
        .find_map(|url| url.as_str()?.parse().ok())
}

fn enabled(app: &AppHandle) -> bool {
    let data = app
        .path()
        .app_data_dir()
        .ok()
        .and_then(|path| fs::read(path.join("auto-update-pref.json")).ok());
    data.and_then(|data| serde_json::from_slice::<Value>(&data).ok())
        .is_none_or(|data| data["enabled"] != false)
}

fn write_preference(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let directory = app
        .path()
        .app_data_dir()
        .map_err(|error| error.to_string())?;
    fs::create_dir_all(&directory).map_err(|error| error.to_string())?;
    let mut staged =
        tempfile::NamedTempFile::new_in(&directory).map_err(|error| error.to_string())?;
    serde_json::to_writer(&mut staged, &json!({ "enabled": enabled }))
        .map_err(|error| error.to_string())?;
    staged
        .as_file()
        .sync_all()
        .map_err(|error| error.to_string())?;
    staged
        .persist(directory.join("auto-update-pref.json"))
        .map_err(|error| error.to_string())?;
    Ok(())
}

async fn check(app: &AppHandle) -> Value {
    if configured(app).is_none() {
        return json!({ "available": false, "supported": false, "error": "Auto-update is not configured for this package." });
    }
    let state = app.state::<AutoUpdate>();
    let _checking = state.check.lock().await;
    {
        let mut current = state.state.lock().unwrap();
        if matches!(current.status.phase, Phase::Downloading | Phase::Ready) {
            return current.status.availability();
        }
        current.status.is_checking = true;
    }
    let result = async {
        let routing = app.state::<NetworkProxy>().routing()?;
        app.updater_builder()
            .version_comparator(|current, release| {
                crate::windows_version::newer(&current.to_string(), &release.version.to_string())
            })
            .timeout(Duration::from_secs(30))
            .configure_client(move |client| routing.configure(client))
            .build()
            .map_err(|error| error.to_string())?
            .check()
            .await
            .map_err(|error| error.to_string())
    }
    .await;
    let mut current = state.state.lock().unwrap();
    current.status.is_checking = false;
    let update = match result {
        Ok(Some(update)) => update,
        Ok(None) => {
            current.status = Status::default();
            current.update = None;
            current.bytes = None;
            drop(current);
            let _ = app.emit("netcatty:update:update-not-available", ());
            return json!({ "available": false, "supported": true });
        }
        Err(error) => return json!({ "available": false, "supported": true, "error": error }),
    };
    current.status = Status {
        phase: Phase::Available,
        version: Some(crate::windows_version::display(&update.version)),
        release_notes: Some(update.body.clone().unwrap_or_default()),
        release_date: update.date
            .and_then(|date| chrono::DateTime::from_timestamp(date.unix_timestamp(), date.nanosecond()))
            .map(|date| date.to_rfc3339()),
        ..Status::default()
    };
    let details = current.status.availability();
    current.update = Some(update);
    current.bytes = None;
    drop(current);
    let _ = app.emit("netcatty:update:update-available", &details);
    if enabled(app) {
        let target = app.clone();
        tauri::async_runtime::spawn(async move {
            download(&target).await;
        });
    }
    details
}

async fn download(app: &AppHandle) -> Value {
    let state = app.state::<AutoUpdate>();
    let update = {
        let mut current = state.state.lock().unwrap();
        if matches!(current.status.phase, Phase::Downloading | Phase::Ready) {
            return json!({ "success": true });
        }
        if current.status.is_checking {
            return json!({ "success": false, "error": "An update check is already running." });
        }
        let Some(update) = current.update.clone() else {
            return json!({ "success": false, "error": "No update is available." });
        };
        current.status.phase = Phase::Downloading;
        current.status.percent = 0;
        current.status.error = None;
        update
    };
    let mut transferred = 0_u64;
    let started = Instant::now();
    let mut last = started;
    let result = update.download(|size, total| {
        transferred = transferred.saturating_add(size as u64);
        let percent = total.filter(|total| *total > 0).map_or(0.0, |total| (transferred as f64 * 100.0 / total as f64).min(100.0));
        if last.elapsed() < Duration::from_millis(150) && percent < 100.0 { return; }
        last = Instant::now();
        state.state.lock().unwrap().status.percent = percent.round() as u64;
        let _ = app.emit("netcatty:update:download-progress", json!({
            "percent": percent, "transferred": transferred, "total": total.unwrap_or(0),
            "bytesPerSecond": (transferred as f64 / started.elapsed().as_secs_f64().max(0.001)) as u64,
        }));
    }, || {}).await;
    let mut current = state.state.lock().unwrap();
    match result {
        Ok(bytes) => {
            current.bytes = Some(bytes.into());
            current.status.phase = Phase::Ready;
            current.status.percent = 100;
            drop(current);
            let _ = app.emit("netcatty:update:downloaded", ());
            json!({ "success": true })
        }
        Err(error) => {
            let message = error.to_string();
            current.bytes = None;
            current.status.phase = Phase::Error;
            current.status.error = Some(message.clone());
            current.status.percent = 0;
            drop(current);
            let _ = app.emit("netcatty:update:error", json!({ "error": message }));
            json!({ "success": false, "error": message })
        }
    }
}

async fn install(app: &AppHandle) -> Value {
    let state = app.state::<AutoUpdate>();
    let (update, bytes) = {
        let mut state = state.state.lock().unwrap();
        if state.installing {
            return json!(null);
        }
        let (Some(update), Some(bytes)) = (state.update.clone(), state.bytes.clone()) else {
            return json!(null);
        };
        state.installing = true;
        (update, bytes)
    };
    let labels: Vec<_> = app
        .webview_windows()
        .into_keys()
        .filter(|name| {
            name == "main"
                || name.starts_with("session-window-")
                || name.starts_with("editor-window-")
                || name.starts_with("terminal-popup-")
        })
        .collect();
    if !app
        .state::<EditorWindows>()
        .can_apply_update(app, &labels)
        .await
    {
        state.state.lock().unwrap().installing = false;
        let _ = app.emit("netcatty:update:needs-save", ());
        return json!(null);
    }
    crate::log_shutdown::finalize_for_update(app, &labels).await;
    let result = tauri::async_runtime::spawn_blocking(move || update.install(&*bytes)).await;
    let error = match result {
        Ok(Ok(())) => return json!(null),
        Ok(Err(error)) => error.to_string(),
        Err(error) => error.to_string(),
    };
    let mut state = state.state.lock().unwrap();
    state.installing = false;
    state.status.phase = Phase::Error;
    state.status.error = Some(error.clone());
    drop(state);
    let _ = app.emit("netcatty:update:error", json!({ "error": error }));
    json!(null)
}
