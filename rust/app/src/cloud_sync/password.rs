use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};
use zeroize::Zeroizing;

use crate::{app_lock::AppLock, credentials};

const PASSWORD_FILE: &str = "netcatty_cloud_sync_master_password_v1";
const PASSWORD_AVAILABLE: &str = "netcatty:cloudSync:session:passwordAvailable";

#[derive(Default)]
pub struct SessionPassword(Mutex<Option<Zeroizing<String>>>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Action {
    Get,
    Set,
    Clear,
}

fn password_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_data_dir()
        .ok()
        .map(|dir| dir.join(PASSWORD_FILE))
}

fn stored(app: &AppHandle) -> Option<Zeroizing<String>> {
    let body = fs::read_to_string(password_path(app)?).ok()?;
    let password = credentials::unprotect(app, &format!("{}{body}", credentials::PREFIX))?;
    (!password.is_empty()).then(|| Zeroizing::new(password))
}

fn write_password(path: &Path, protected: &str) -> Result<(), Box<dyn std::error::Error>> {
    let parent = path.parent().ok_or("Missing cloud sync data directory")?;
    fs::create_dir_all(parent)?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(protected.as_bytes())?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

#[tauri::command]
pub async fn cloud_sync_session_password(
    app: AppHandle,
    action: Action,
    password: Option<String>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<SessionPassword>();
        let mut cached = state.0.lock().unwrap();
        let lock = app.state::<AppLock>();
        if matches!(action, Action::Get) {
            if lock.require_unlocked().is_err() {
                return Ok(Value::Null);
            }
            if cached.is_none() {
                *cached = stored(&app);
            }
            if lock.require_unlocked().is_err() {
                return Ok(Value::Null);
            }
            return Ok(json!(cached.as_ref().map(|password| password.as_str())));
        }
        if matches!(action, Action::Set) {
            lock.require_unlocked()?;
        }
        *cached = if matches!(action, Action::Set) {
            password
                .filter(|value| !value.is_empty())
                .map(Zeroizing::new)
        } else {
            None
        };
        let path = password_path(&app);
        if let Some(password) = cached.as_ref() {
            if let (Some(path), Ok(Some(protected))) = (path, credentials::protect(&app, password))
                && let Some(body) = protected.strip_prefix(credentials::PREFIX)
            {
                let _ = write_password(&path, body);
            }
            drop(cached);
            let _ = app.emit(PASSWORD_AVAILABLE, ());
        } else if let Some(path) = path {
            let _ = fs::remove_file(path);
        }
        Ok(json!(true))
    })
    .await
    .map_err(|error| error.to_string())?
}
