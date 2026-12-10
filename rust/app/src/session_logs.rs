use std::collections::{HashMap, HashSet};
use std::fs::{self, Metadata};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

use crate::app_lock::AppLock;
use crate::dialogs::{self, Filter, Options};

pub mod live;

const TIMESTAMP: &str = r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}-[0-9]{2}-[0-9]{2}";
static LOG_TIMESTAMP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"\A{TIMESTAMP}\z")).expect("valid log timestamp pattern")
});
static LOG_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"(?i)\A(?:.+_)?{TIMESTAMP}\.(?:txt|log|html)\z"))
        .expect("valid log filename pattern")
});
static RESERVED_NAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\A(?:con|prn|aux|nul|(?:com|lpt)[1-9¹²³])(?:\..*)?\z")
        .expect("valid Windows device name pattern")
});

#[derive(Default)]
pub struct LogExports(Mutex<HashMap<String, ExportChoice>>);

struct ExportChoice {
    token: Uuid,
    path: PathBuf,
    selected: Instant,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Format {
    Txt,
    Raw,
    Html,
}

impl Format {
    fn extension(self) -> &'static str {
        match self {
            Self::Txt => "txt",
            Self::Raw => "log",
            Self::Html => "html",
        }
    }
}

fn safe_segment(value: &str, fallback: &str) -> String {
    let replaced = value.replace(
        |character: char| character.is_control() || "<>:\"/\\|?*".contains(character),
        "_",
    );
    let trimmed = replaced
        .trim_matches(|character: char| character.is_whitespace() || character == '\u{feff}');
    if matches!(trimmed, "" | "." | "..") {
        return fallback.into();
    }
    let without_dots = trimmed.trim_end_matches('.');
    let mut safe = without_dots.to_owned() + &"_".repeat(trimmed.len() - without_dots.len());
    if RESERVED_NAME.is_match(&safe) {
        // Windows also reserves device basenames followed by an extension.
        let index = safe.find('.').unwrap_or(safe.len());
        safe.insert(index, '_');
    }
    safe
}

fn validate_timestamp(timestamp: &str) -> Result<(), String> {
    LOG_TIMESTAMP
        .is_match(timestamp)
        .then_some(())
        .ok_or_else(|| "Invalid log timestamp".into())
}

#[tauri::command]
pub async fn choose_session_log_export(
    window: WebviewWindow,
    host: String,
    timestamp: String,
    format: Format,
) -> Result<Value, String> {
    validate_timestamp(&timestamp)?;
    let default_path = format!(
        "{}_{}.{}",
        safe_segment(&host, "session"),
        timestamp,
        format.extension()
    );
    let options = Options::save_file(
        default_path.into(),
        vec![
            Filter::new("Text Files", &["txt"]),
            Filter::new("Log Files", &["log"]),
            Filter::new("HTML Files", &["html"]),
            Filter::new("All Files", &["*"]),
        ],
    );
    let Some(path) = dialogs::select_path(window.clone(), options).await? else {
        return Ok(Value::Null);
    };
    window.state::<AppLock>().require_unlocked()?;
    let extension = path.extension().and_then(|ext| ext.to_str());
    let format = match extension {
        Some("html") => "html",
        Some("log" | "raw") => "raw",
        Some(_) => "txt",
        None => match format {
            Format::Html => "html",
            Format::Txt | Format::Raw => "txt",
        },
    };
    let token = Uuid::new_v4();
    window.state::<LogExports>().0.lock().unwrap().insert(
        window.label().into(),
        ExportChoice {
            token,
            path,
            selected: Instant::now(),
        },
    );
    Ok(json!({ "token": token.to_string(), "format": format }))
}

#[tauri::command]
pub async fn write_session_log_export(
    window: WebviewWindow,
    token: String,
    content: String,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let token = Uuid::parse_str(&token).map_err(|_| "Invalid session log selection")?;
    let exports = window.state::<LogExports>();
    let choice = {
        let mut choices = exports.0.lock().unwrap();
        if choices.get(window.label()).is_none_or(|choice| {
            choice.token != token || choice.selected.elapsed() > Duration::from_secs(300)
        }) {
            return Err("Session log selection has expired".into());
        }
        choices.remove(window.label()).unwrap()
    };
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        write_log(&choice.path, content.as_bytes()).map_err(|error| error.to_string())?;
        Ok(json!({ "success": true, "filePath": choice.path }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AutoSave {
    directory: PathBuf,
    host: String,
    timestamp: String,
    format: Format,
    content: String,
}

fn safe_entry(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return false;
        }
    }
    !metadata.is_symlink()
}

fn absolute_directory(directory: &Path) -> io::Result<()> {
    if directory.is_absolute() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "A session logs directory must be an absolute path",
        ))
    }
}

fn write_log(path: &Path, bytes: &[u8]) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if !safe_entry(&metadata) || !metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Session log destination must be a regular file",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing log directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

impl AutoSave {
    fn save(&self) -> Result<PathBuf, String> {
        let (display, path) =
            automatic_destination(&self.directory, &self.host, &self.timestamp, self.format)?;
        write_log(&path, self.content.as_bytes()).map_err(|error| error.to_string())?;
        Ok(display)
    }
}

fn automatic_destination(
    directory: &Path,
    host: &str,
    timestamp: &str,
    format: Format,
) -> Result<(PathBuf, PathBuf), String> {
    validate_timestamp(timestamp)?;
    let resolve = || {
        absolute_directory(directory)?;
        fs::create_dir_all(directory)?;
        let host = safe_segment(host, "unknown");
        let root = fs::canonicalize(directory)?;
        let host_dir = root.join(&host);
        match fs::create_dir(&host_dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        let metadata = fs::symlink_metadata(&host_dir)?;
        if !safe_entry(&metadata)
            || !metadata.is_dir()
            || fs::canonicalize(&host_dir)?.parent() != Some(&root)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid session log host directory",
            ));
        }
        let name = format!("{timestamp}.{}", format.extension());
        Ok((directory.join(host).join(&name), host_dir.join(name)))
    };
    resolve().map_err(|error| error.to_string())
}

#[tauri::command]
pub async fn auto_save_session_log(window: WebviewWindow, log: AutoSave) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        Ok(match log.save() {
            Ok(path) => json!({ "success": true, "filePath": path }),
            Err(error) => json!({ "success": false, "error": error }),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(Default)]
struct ClearReport {
    deleted: usize,
    failed: usize,
}

fn is_log(entry: &fs::DirEntry, metadata: &Metadata) -> bool {
    safe_entry(metadata)
        && metadata.is_file()
        && LOG_NAME.is_match(&entry.file_name().to_string_lossy())
}

fn remove_log(path: &Path, report: &mut ClearReport) -> bool {
    match fs::remove_file(path) {
        Ok(()) => {
            report.deleted += 1;
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => true,
        Err(_) => {
            report.failed += 1;
            false
        }
    }
}

fn verified_entry(entry: io::Result<fs::DirEntry>) -> io::Result<(fs::DirEntry, Metadata)> {
    let entry = entry?;
    let metadata = fs::symlink_metadata(entry.path())?;
    Ok((entry, metadata))
}

fn clear_host(
    path: &Path,
    root: &Path,
    active: &HashSet<&Path>,
    report: &mut ClearReport,
) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    if !safe_entry(&metadata) || fs::canonicalize(path)?.parent() != Some(root) {
        return Ok(());
    }
    let mut files = Vec::new();
    let mut only_logs = !active.iter().any(|file| file.parent() == Some(path));
    for entry in fs::read_dir(path)? {
        let (entry, metadata) = verified_entry(entry)?;
        let file = entry.path();
        if is_log(&entry, &metadata) && !active.contains(file.as_path()) {
            files.push(file);
        } else {
            only_logs = false;
        }
    }
    let previous_deleted = report.deleted;
    let mut removed_all = !files.is_empty();
    for file in files {
        removed_all &= remove_log(&file, report);
    }
    if only_logs && removed_all && fs::remove_dir(path).is_ok() {
        report.deleted = previous_deleted + 1;
    }
    Ok(())
}

fn clear_logs(directory: &Path, active: &HashSet<&Path>) -> io::Result<ClearReport> {
    absolute_directory(directory)?;
    let mut report = ClearReport::default();
    let root = match fs::canonicalize(directory) {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(report),
        Err(error) => return Err(error),
    };
    for entry in fs::read_dir(&root)? {
        match verified_entry(entry) {
            Ok((entry, metadata)) if is_log(&entry, &metadata) => {
                if !active.contains(entry.path().as_path()) {
                    remove_log(&entry.path(), &mut report);
                }
            }
            Ok((entry, metadata)) if safe_entry(&metadata) && metadata.is_dir() => {
                if clear_host(&entry.path(), &root, active, &mut report).is_err() {
                    report.failed += 1;
                }
            }
            Ok(_) => {}
            Err(_) => report.failed += 1,
        }
    }
    Ok(report)
}

fn open_directory(directory: &Path) -> io::Result<()> {
    absolute_directory(directory)?;
    if !fs::metadata(directory)?.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotADirectory,
            "Invalid session logs directory",
        ));
    }
    let explorer = if cfg!(windows) {
        "explorer.exe"
    } else if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let mut child = Command::new(explorer).arg(directory).spawn()?;
    if cfg!(windows) {
        let _ = child.wait();
    } else if !child.wait()?.success() {
        return Err(io::Error::other(
            "Could not open the session logs directory",
        ));
    }
    Ok(())
}

#[tauri::command]
pub async fn session_logs_directory(
    window: WebviewWindow,
    directory: PathBuf,
    clear: bool,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        let result = if clear {
            window.state::<live::LiveLogs>().clear(&directory).map(|report| {
                json!({ "success": true, "deletedCount": report.deleted, "failedCount": report.failed })
            })
        } else {
            open_directory(&directory).map(|()| json!({ "success": true }))
        };
        Ok(result.unwrap_or_else(|error| {
            let mut result = json!({ "success": false, "error": error.to_string() });
            if clear {
                result["deletedCount"] = json!(0);
                result["failedCount"] = json!(0);
            }
            result
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_in_a_safe_directory_and_clears_only_known_log_artifacts() {
        let root = tempfile::tempdir().unwrap();
        let log = AutoSave {
            directory: root.path().into(),
            host: "aux.txt".into(),
            timestamp: "2026-03-04T05-06-07".into(),
            format: Format::Raw,
            content: "\u{1b}[32m终端\u{1b}[0m".into(),
        };
        let saved = log.save().unwrap();
        assert_eq!(saved, root.path().join("aux_.txt/2026-03-04T05-06-07.log"));
        assert_eq!(fs::read_to_string(&saved).unwrap(), log.content);
        fs::write(root.path().join("aux_.txt/research.log"), "user file").unwrap();
        fs::create_dir(root.path().join("纯日志")).unwrap();
        fs::write(
            root.path().join("纯日志/host_2026-03-04T05-06-07.html"),
            "export",
        )
        .unwrap();
        fs::write(root.path().join("notes.txt"), "external file").unwrap();
        let result = clear_logs(root.path(), &HashSet::new()).unwrap();
        assert_eq!((result.deleted, result.failed), (2, 0));
        assert!(!saved.exists());
        assert!(!root.path().join("纯日志").exists());
        assert!(root.path().join("aux_.txt/research.log").is_file());
        assert!(root.path().join("notes.txt").is_file());
    }

    #[test]
    fn rejects_unsafe_paths_and_preserves_existing_content_on_write_error() {
        assert_eq!(safe_segment("  .  ", "session"), "session");
        assert_eq!(safe_segment("../host\\name:", "session"), ".._host_name_");
        assert!(validate_timestamp("../2000-01-01T00-00-00").is_err());
        // A folder that happens to use the log's name is never treated as a file.
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("2000-01-01T00-00-00.txt");
        fs::create_dir(&path).unwrap();
        fs::write(path.join("note"), "keep").unwrap();
        assert!(write_log(&path, b"replace").is_err());
        assert_eq!(fs::read_to_string(path.join("note")).unwrap(), "keep");
    }
}
