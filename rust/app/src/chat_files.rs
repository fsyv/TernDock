use std::{
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

use regex::Regex;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{app_lock::AppLock, dialogs};

const MAX_BACKUP_BYTES: usize = 64 * 1024 * 1024;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const MAX_GENERATIONS: usize = 5;
const BACKUP_PREFIX: &str = "ai-sessions-";

#[derive(Default)]
pub struct ChatBackups(Mutex<()>);

#[tauri::command]
pub async fn ai_sessions_backup(window: WebviewWindow, operation: String, payload: Value) -> Value {
    let dialog_action = matches!(operation.as_str(), "import" | "export");
    let success_key = if dialog_action { "success" } else { "ok" };
    if let Err(error) = window.state::<AppLock>().require_unlocked() {
        return json!({(success_key): false, "error": error});
    }
    if dialog_action {
        return backup_dialog(window, &operation, &payload).await;
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        let backups = window.state::<ChatBackups>();
        let _guard = backups.0.lock().map_err(|error| error.to_string())?;
        window.state::<AppLock>().require_unlocked()?;
        let dir = backup_directory(&window).map_err(|_| "no-backup-dir".to_string())?;
        match operation.as_str() {
            "write" => write_generation(&dir, &payload),
            "readLatest" => Ok(read_latest_generation(&dir)),
            _ => Err("invalid-operation".into()),
        }
    })
    .await;
    match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => json!({"ok": false, "error": error}),
        Err(error) => json!({"ok": false, "error": error.to_string()}),
    }
}

fn backup_directory(window: &WebviewWindow) -> io::Result<PathBuf> {
    let dir = window
        .path()
        .app_data_dir()
        .map_err(io::Error::other)?
        .join("ai-sessions-backup");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn timestamp_token() -> String {
    chrono::Utc::now().format("%Y%m%dT%H%M%S-%3fZ").to_string()
}

fn generations(dir: &Path) -> Vec<String> {
    let mut files: Vec<_> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| name.starts_with(BACKUP_PREFIX) && name.ends_with(".json"))
        .collect();
    files.sort_unstable_by(|left, right| right.cmp(left));
    files
}

fn write_generation(dir: &Path, payload: &Value) -> Result<Value, String> {
    let content = backup_json(payload)?;
    if content.len() > MAX_BACKUP_BYTES {
        return Err("payload-too-large".into());
    }
    let name = format!("{BACKUP_PREFIX}{}.json", timestamp_token());
    let write = || -> io::Result<()> {
        let mut temp = tempfile::NamedTempFile::new_in(dir)?;
        temp.write_all(content.as_bytes())?;
        temp.as_file().sync_all()?;
        temp.persist(dir.join(&name))?;
        Ok(())
    };
    write().map_err(|error| error.to_string())?;
    for file in generations(dir).into_iter().skip(MAX_GENERATIONS) {
        let _ = fs::remove_file(dir.join(file));
    }
    Ok(json!({"ok": true, "file": name}))
}

fn backup_json(payload: &Value) -> Result<&str, String> {
    payload["json"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| "invalid-json".into())
}

fn read_latest_generation(dir: &Path) -> Value {
    for file in generations(dir) {
        let mut content = String::new();
        let read = fs::File::open(dir.join(&file)).and_then(|input| {
            input
                .take(MAX_BACKUP_BYTES as u64 + 1)
                .read_to_string(&mut content)
        });
        if read.is_ok() && content.len() <= MAX_BACKUP_BYTES && valid_session_array(&content) {
            return json!({"ok": true, "json": content, "file": file});
        }
    }
    json!({"ok": false})
}

fn valid_session_array(content: &str) -> bool {
    let Ok(sessions) = serde_json::from_str::<Vec<Value>>(content) else {
        return false;
    };
    sessions.is_empty()
        || sessions.iter().any(|entry| {
            ["id", "title", "agentId"]
                .iter()
                .all(|key| entry[*key].is_string())
                && entry["scope"]["type"].is_string()
                && entry["updatedAt"].as_f64().is_some_and(f64::is_finite)
                && entry["messages"].as_array().is_some_and(|messages| {
                    messages.iter().all(|message| {
                        ["id", "role", "content"]
                            .iter()
                            .all(|key| message[*key].is_string())
                            && message["timestamp"].as_f64().is_some_and(f64::is_finite)
                    })
                })
        })
}

async fn backup_dialog(window: WebviewWindow, operation: &str, payload: &Value) -> Value {
    let filters = vec![dialogs::Filter::new("JSON", &["json"])];
    let export_content = if operation == "export" {
        if backup_directory(&window).is_err() {
            return json!({"success": false, "error": "no-backup-dir"});
        }
        match backup_json(payload) {
            Ok(content) => Some(content.to_owned()),
            Err(error) => return json!({"success": false, "error": error}),
        }
    } else {
        None
    };
    let options = if export_content.is_some() {
        dialogs::Options::save_file(format!("export-{}.json", timestamp_token()).into(), filters)
    } else {
        dialogs::Options::open_file("Select File", PathBuf::new(), filters)
    };
    let path = match dialogs::select_path(window.clone(), options).await {
        Ok(Some(path)) => path,
        Ok(None) => return json!({"success": false, "canceled": true}),
        Err(error) => return json!({"success": false, "error": error}),
    };
    let result = tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        window.state::<AppLock>().require_unlocked()?;
        if let Some(content) = export_content {
            fs::write(&path, content).map_err(|error| error.to_string())?;
            Ok(json!({"success": true, "filePath": path}))
        } else {
            let bytes = fs::read(path).map_err(|error| error.to_string())?;
            Ok(json!({"success": true, "json": String::from_utf8_lossy(&bytes)}))
        }
    })
    .await;
    match result {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => json!({"success": false, "error": error}),
        Err(error) => json!({"success": false, "error": error.to_string()}),
    }
}

#[tauri::command]
pub async fn ai_chat_save_text_file(window: WebviewWindow, input: Value) -> Value {
    let Some((name, content, extension)) = validate_text_file(&input) else {
        return json!({"status": "invalid"});
    };
    let options = dialogs::Options::save_file(
        name.into(),
        vec![dialogs::Filter::new(
            &extension.to_uppercase(),
            &[&extension],
        )],
    );
    let path = match dialogs::select_path(window.clone(), options).await {
        Ok(Some(path)) => path,
        Ok(None) => return json!({"status": "cancelled"}),
        Err(_) => return json!({"status": "failed"}),
    };
    if !path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(&extension))
    {
        return json!({"status": "invalid"});
    }
    let content = content.to_owned();
    let result = tauri::async_runtime::spawn_blocking(move || -> io::Result<()> {
        window
            .state::<AppLock>()
            .require_unlocked()
            .map_err(io::Error::other)?;
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?
            .write_all(content.as_bytes())
    })
    .await;
    let status = match result {
        Ok(Ok(())) => "saved",
        Ok(Err(error)) if error.kind() == io::ErrorKind::AlreadyExists => "exists",
        _ => "failed",
    };
    json!({"status": status})
}

fn validate_text_file(input: &Value) -> Option<(&str, &str, String)> {
    static INVALID_NAME: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"[/\\:<>"|?*\p{Cc}\p{Cf}]|(?i)^(?:CON|PRN|AUX|NUL|COM[1-9¹²³]|LPT[1-9¹²³])(?:[ .]|$)"#)
            .expect("valid chat filename pattern")
    });
    if input.as_object()?.len() != 2 {
        return None;
    }
    let name = input["name"].as_str()?;
    let content = input["content"].as_str()?;
    let extension = name.rsplit_once('.')?.1.to_ascii_lowercase();
    if name.encode_utf16().count() > 128
        || name
            != name
                .trim_matches(|c: char| (c.is_whitespace() && c != '\u{0085}') || c == '\u{feff}')
        || name.starts_with('.')
        || INVALID_NAME.is_match(name)
        || !matches!(extension.as_str(), "txt" | "md" | "csv" | "tsv" | "json")
        || content.len() > MAX_TEXT_BYTES
        || content.contains('\0')
    {
        return None;
    }
    Some((name, content, extension))
}
