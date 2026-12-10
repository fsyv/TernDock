use std::ffi::OsString;
use std::fs::{File, OpenOptions};

use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::*;

type SessionKey = (String, String);
type LogKey = (SessionKey, bool);

#[derive(Default)]
pub struct LiveLogs(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    choices: HashMap<SessionKey, SelectedFile>,
    files: HashMap<LogKey, LogFile>,
}

struct SelectedFile {
    choice: ExportChoice,
    format: Format,
}

struct LogFile {
    id: Uuid,
    path: PathBuf,
    display: PathBuf,
    writer: Option<Writer>,
}

enum Writer {
    Append(File),
    Snapshot,
}

impl LiveLogs {
    pub(super) fn clear(&self, path: &Path) -> io::Result<ClearReport> {
        let registry = self.0.lock().unwrap();
        let active = registry
            .files
            .values()
            .filter(|file| file.writer.is_some())
            .map(|file| file.path.as_path())
            .collect();
        clear_logs(path, &active)
    }

    pub(crate) fn remove_window(&self, window: &str) {
        let mut registry = self.0.lock().unwrap();
        registry.choices.retain(|(owner, _), _| owner != window);
        registry.files.retain(|((owner, _), _), _| owner != window);
    }
}

fn key(window: &WebviewWindow, session_id: &str) -> Result<SessionKey, String> {
    if session_id.trim().is_empty() {
        return Err("Missing sessionId".into());
    }
    Ok((window.label().into(), session_id.into()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualSelection {
    session_id: String,
    session_name: Option<String>,
    preferred_directory: Option<String>,
    format: Format,
    timestamp: String,
}

async fn normalize_path(
    window: WebviewWindow,
    path: PathBuf,
    extension: &'static str,
) -> Result<Option<PathBuf>, String> {
    if path
        .extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
    {
        return Ok(Some(path));
    }
    let mut normalized = path.into_os_string();
    normalized.push(format!(".{extension}"));
    let path = PathBuf::from(normalized);
    tauri::async_runtime::spawn_blocking(move || match fs::symlink_metadata(&path) {
        Ok(_) => {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            let result = window
                .dialog()
                .message(format!("“{name}” already exists."))
                .title("Overwrite session log?")
                .kind(MessageDialogKind::Warning)
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Overwrite".into(),
                    "Cancel".into(),
                ))
                .blocking_show();
            Ok(result.then_some(path))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Some(path)),
        Err(error) => Err(error.to_string()),
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn choose_live_log(
    window: WebviewWindow,
    selection: ManualSelection,
) -> Result<Value, String> {
    let key = key(&window, &selection.session_id)?;
    validate_timestamp(&selection.timestamp)?;
    let label = selection
        .session_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .unwrap_or(&selection.session_id);
    let extension = selection.format.extension();
    let directory = selection
        .preferred_directory
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(dirs::home_dir);
    let file_name = format!(
        "{}_{}.{}",
        safe_segment(label, "session"),
        selection.timestamp,
        extension
    );
    let path = directory
        .map(|directory| directory.join(&file_name))
        .unwrap_or_else(|| file_name.into());
    let kind = match selection.format {
        Format::Txt => "Text Files",
        Format::Raw => "Log Files",
        Format::Html => "HTML Files",
    };
    let options = Options::save_file(
        path,
        vec![
            Filter::new(kind, &[extension]),
            Filter::new("All Files", &["*"]),
        ],
    );
    let canceled = || json!({ "success": true, "canceled": true });
    let Some(path) = dialogs::select_path(window.clone(), options).await? else {
        return Ok(canceled());
    };
    let Some(path) = normalize_path(window.clone(), path, extension).await? else {
        return Ok(canceled());
    };
    window.state::<AppLock>().require_unlocked()?;
    let token = Uuid::new_v4();
    let file_path = path.clone();
    window.state::<LiveLogs>().0.lock().unwrap().choices.insert(
        key,
        SelectedFile {
            choice: ExportChoice {
                token,
                path,
                selected: Instant::now(),
            },
            format: selection.format,
        },
    );
    Ok(
        json!({ "success": true, "canceled": false, "selectionToken": token.to_string(), "filePath": file_path, "format": selection.format.value() }),
    )
}

impl Format {
    fn value(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Raw => "raw",
            Self::Html => "html",
        }
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum LogSource {
    Manual {
        selection_token: String,
    },
    Automatic {
        directory: PathBuf,
        host: String,
        timestamp: String,
        format: Format,
    },
}

fn manual_destination(
    registry: &mut Registry,
    key: &SessionKey,
    id: &str,
) -> Result<(PathBuf, PathBuf, Format), String> {
    let id = Uuid::parse_str(id).map_err(|_| "Invalid session log selection")?;
    let valid = registry.choices.get(key).is_some_and(|entry| {
        entry.choice.token == id && entry.choice.selected.elapsed() <= Duration::from_secs(300)
    });
    if !valid {
        return Err("Invalid or expired session log selection".into());
    }
    let selected = registry.choices.remove(key).unwrap();
    let display = selected.choice.path;
    absolute_directory(&display).map_err(|error| error.to_string())?;
    let parent = display.parent().ok_or("Missing log directory")?;
    let path = fs::canonicalize(parent)
        .map_err(|error| error.to_string())?
        .join(display.file_name().ok_or("Missing log filename")?);
    Ok((display, path, selected.format))
}

impl Registry {
    fn start(&mut self, key: SessionKey, source: LogSource) -> Result<Value, String> {
        let log_key = (key.clone(), matches!(source, LogSource::Manual { .. }));
        if self
            .files
            .get(&log_key)
            .is_some_and(|file| file.writer.is_some())
        {
            return Err("Session log is already active".into());
        }
        let id = Uuid::new_v4();
        let (display, path, format) = match source {
            LogSource::Manual { selection_token } => {
                manual_destination(self, &key, &selection_token)?
            }
            LogSource::Automatic {
                directory,
                host,
                timestamp,
                format,
            } => {
                let (mut display, mut path) =
                    automatic_destination(&directory, &host, &timestamp, format)?;
                if self
                    .files
                    .values()
                    .any(|file| file.path == path && file.writer.is_some())
                {
                    let name = format!("{id}_{timestamp}.{}", format.extension());
                    path.set_file_name(&name);
                    display.set_file_name(name);
                }
                (display, path, format)
            }
        };
        if self
            .files
            .values()
            .any(|file| file.path == path && file.writer.is_some())
        {
            return Err("A session is already writing to that file".into());
        }
        let writer = match format {
            Format::Raw => {
                write_log(&path, b"").map_err(|error| error.to_string())?;
                Writer::Append(
                    OpenOptions::new()
                        .append(true)
                        .open(&path)
                        .map_err(|error| error.to_string())?,
                )
            }
            Format::Txt | Format::Html => Writer::Snapshot,
        };
        let result = json!({ "id": id.to_string(), "filePath": display, "format": format.value() });
        self.files.insert(
            log_key,
            LogFile {
                id,
                path,
                display,
                writer: Some(writer),
            },
        );
        Ok(result)
    }
}

#[tauri::command]
pub async fn start_live_log(
    window: WebviewWindow,
    session_id: String,
    source: LogSource,
) -> Result<Value, String> {
    let key = key(&window, &session_id)?;
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        window
            .state::<LiveLogs>()
            .0
            .lock()
            .unwrap()
            .start(key, source)
    })
    .await
    .map_err(|error| error.to_string())?
}

impl LogFile {
    fn update(&mut self, content: Option<&str>, finalize: bool) -> io::Result<()> {
        let writer = self
            .writer
            .as_mut()
            .ok_or_else(|| io::Error::other("Session log has already stopped"))?;
        match writer {
            Writer::Append(file) => {
                let length = file.metadata()?.len();
                let result = (|| -> io::Result<()> {
                    if let Some(content) = content {
                        file.write_all(content.as_bytes())?;
                    }
                    if finalize {
                        file.sync_all()?;
                    }
                    Ok(())
                })();
                if let Err(error) = result {
                    file.set_len(length)?;
                    return Err(error);
                }
            }
            Writer::Snapshot => {
                if let Some(content) = content {
                    write_log(&self.path, content.as_bytes())?;
                }
            }
        }
        if finalize {
            self.writer = None;
        }
        Ok(())
    }
}

#[tauri::command]
pub async fn update_live_log(
    window: WebviewWindow,
    session_id: String,
    manual: bool,
    id: String,
    content: Option<String>,
    finalize: bool,
) -> Result<(), String> {
    let key = (key(&window, &session_id)?, manual);
    let id = Uuid::parse_str(&id).map_err(|_| "Invalid session log ID")?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = window.state::<LiveLogs>();
        let mut registry = state.0.lock().unwrap();
        let file = registry
            .files
            .get_mut(&key)
            .filter(|file| file.id == id)
            .ok_or("Session log was replaced")?;
        file.update(content.as_deref(), finalize)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn forget_live_log(
    window: WebviewWindow,
    session_id: String,
    manual: bool,
    id: String,
) -> Result<(), String> {
    let key = (key(&window, &session_id)?, manual);
    let id = Uuid::parse_str(&id).map_err(|_| "Invalid session log ID")?;
    let state = window.state::<LiveLogs>();
    let mut registry = state.0.lock().unwrap();
    if registry.files.get(&key).is_some_and(|file| file.id == id) {
        registry.files.remove(&key);
    }
    Ok(())
}

fn reveal(path: &Path) -> io::Result<()> {
    if cfg!(windows) {
        let mut parameter = OsString::from("/select,");
        parameter.push(path);
        let _ = Command::new("explorer.exe").arg(parameter).status()?;
    } else if cfg!(target_os = "macos") {
        if !Command::new("open").arg("-R").arg(path).status()?.success() {
            return Err(io::Error::other("Could not show the session log in Finder"));
        }
    } else {
        open_directory(
            path.parent()
                .ok_or_else(|| io::Error::other("Missing log directory"))?,
        )?;
    }
    Ok(())
}

#[tauri::command]
pub async fn locate_live_log(
    window: WebviewWindow,
    session_id: String,
    id: String,
    manual: bool,
    reveal_file: bool,
) -> Result<Value, String> {
    let key = (key(&window, &session_id)?, manual);
    let id = Uuid::parse_str(&id).map_err(|_| "Invalid session log ID")?;
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        let file = window
            .state::<LiveLogs>()
            .0
            .lock()
            .unwrap()
            .files
            .get(&key)
            .filter(|file| file.id == id && file.path.is_file())
            .map(|file| file.display.clone());
        let Some(path) = file else {
            return Ok(
                json!({ "success": false, "error": "No saved log is available for this session" }),
            );
        };
        if reveal_file {
            reveal(&path).map_err(|error| error.to_string())?;
        }
        Ok(json!({ "success": true, "filePath": path }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserves_active_files_and_retires_session_tokens() {
        let state = LiveLogs::default();
        let root = tempfile::tempdir().unwrap();
        let key = ("main".to_string(), "session".to_string());
        let log_key = (key.clone(), false);
        let destination = || LogSource::Automatic {
            directory: root.path().into(),
            host: "fixture".into(),
            timestamp: "2026-03-04T05-06-07".into(),
            format: Format::Raw,
        };
        let id = {
            let mut registry = state.0.lock().unwrap();
            registry.start(key.clone(), destination()).unwrap();
            let file = registry.files.get_mut(&log_key).unwrap();
            file.update(Some("first"), false).unwrap();
            file.id
        };
        assert_eq!(state.clear(root.path()).unwrap().deleted, 0);
        {
            let mut registry = state.0.lock().unwrap();
            let file = registry.files.get_mut(&log_key).unwrap();
            file.update(Some(" second"), true).unwrap();
            assert_eq!(fs::read_to_string(&file.path).unwrap(), "first second");
            assert!(file.update(Some("stale"), false).is_err());
        }
        assert_eq!(state.clear(root.path()).unwrap().deleted, 1);
        let mut registry = state.0.lock().unwrap();
        registry.start(key.clone(), destination()).unwrap();
        assert_ne!(registry.files.get(&log_key).unwrap().id, id);
    }

    #[test]
    fn manual_selection_belongs_to_the_window_and_can_coexist_with_automatic_recording() {
        let root = tempfile::tempdir().unwrap();
        let key = ("main".to_owned(), "session".to_owned());
        let mut registry = Registry::default();
        registry
            .start(
                key.clone(),
                LogSource::Automatic {
                    directory: root.path().into(),
                    host: "fixture".into(),
                    timestamp: "2026-03-04T05-06-07".into(),
                    format: Format::Raw,
                },
            )
            .unwrap();
        let token = Uuid::new_v4();
        let target = root.path().join("manual.html");
        registry.choices.insert(
            key.clone(),
            SelectedFile {
                choice: ExportChoice {
                    token,
                    path: target.clone(),
                    selected: Instant::now(),
                },
                format: Format::Html,
            },
        );
        let source = || LogSource::Manual {
            selection_token: token.to_string(),
        };
        assert!(
            registry
                .start(("settings".into(), key.1.clone()), source())
                .is_err()
        );
        assert!(
            registry
                .start((key.0.clone(), "other".into()), source())
                .is_err()
        );
        let started = registry.start(key.clone(), source()).unwrap();
        assert_eq!(started["filePath"], json!(target));
        let log = registry.files.get_mut(&(key.clone(), true)).unwrap();
        log.update(Some("<html>fixture</html>"), true).unwrap();
        assert_eq!(fs::read_to_string(target).unwrap(), "<html>fixture</html>");
        assert!(registry.start(key.clone(), source()).is_err());
        assert!(registry.files.get(&(key, false)).unwrap().writer.is_some());
    }
}
