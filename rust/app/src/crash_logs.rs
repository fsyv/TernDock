use std::{
    backtrace::Backtrace,
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant, SystemTime},
};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

const FILE_LIMIT: usize = 16 * 1024 * 1024;
const ENTRY_LIMIT: usize = 128 * 1024;
const TAIL_LIMIT: usize = 256 * 1024;
const RETENTION: Duration = Duration::from_secs(30 * 24 * 60 * 60);

pub struct CrashLogs(Arc<Logs>);

struct Logs {
    directory: PathBuf,
    version: String,
    started: Instant,
    output: Mutex<()>,
}

impl CrashLogs {
    pub fn start(profile: PathBuf, version: String) -> Self {
        let logs = Arc::new(Logs {
            directory: profile.join("crash-logs"),
            version,
            started: Instant::now(),
            output: Mutex::new(()),
        });
        let _ = fs::create_dir_all(&logs.directory);
        logs.prune();
        let hook_logs = logs.clone();
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |panic| {
            let message = panic
                .payload()
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.payload().downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unknown");
            let stack = format!(
                "{}\n{}",
                panic
                    .location()
                    .map(|location| location.to_string())
                    .unwrap_or_default(),
                Backtrace::force_capture()
            );
            hook_logs.capture("uncaughtException", message, Some(&stack), None);
            previous_hook(panic);
        }));
        Self(logs)
    }
}

fn log_date(name: &str) -> Option<&str> {
    name.strip_prefix("crash-")?.strip_suffix(".log")
}

fn log_paths(dir: &Path) -> impl Iterator<Item = PathBuf> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            log_date(name.to_str()?)?;
            entry.file_type().ok()?.is_file().then(|| entry.path())
        })
}

fn bounded_text(text: &str, chars: usize) -> String {
    match text.char_indices().nth(chars) {
        Some((end, _)) => format!("{} ... [truncated]", &text[..end]),
        None => text.to_owned(),
    }
}

fn append_bounded(path: &Path, line: &str) -> io::Result<()> {
    if line.len() >= ENTRY_LIMIT {
        return Ok(());
    }
    if let Ok(info) = fs::symlink_metadata(path)
        && (!info.is_file() || info.len() + line.len() as u64 >= FILE_LIMIT as u64)
    {
        return Ok(());
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    file.write_all(format!("{line}\n").as_bytes())
}

fn file_tail(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(limit as u64)))?;
    let mut bytes = Vec::with_capacity(length.min(limit as u64) as usize);
    file.take(limit as u64).read_to_end(&mut bytes)?;
    if length > limit as u64
        && let Some(end) = bytes.iter().position(|byte| *byte == b'\n')
    {
        bytes.drain(..=end);
    }
    Ok(bytes)
}

impl Logs {
    fn prune(&self) {
        for path in log_paths(&self.directory) {
            let Ok(info) = fs::symlink_metadata(&path) else {
                continue;
            };
            if info
                .modified()
                .ok()
                .and_then(|date| SystemTime::now().duration_since(date).ok())
                .is_some_and(|age| age > RETENTION)
            {
                let _ = fs::remove_file(path);
            } else if info.len() > FILE_LIMIT as u64 {
                let _ = self.trim(&path);
            }
        }
    }

    fn trim(&self, path: &Path) -> io::Result<()> {
        let bytes = file_tail(path, FILE_LIMIT)?;
        let end = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let mut temporary = tempfile::NamedTempFile::new_in(&self.directory)?;
        temporary.write_all(&bytes[..end])?;
        temporary.persist(path)?;
        Ok(())
    }

    fn capture(&self, source: &str, message: &str, stack: Option<&str>, extra: Option<Value>) {
        let Ok(_guard) = self.output.try_lock() else {
            return;
        };
        let timestamp = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        let mut entry = json!({
            "timestamp": timestamp, "source": bounded_text(source, 256),
            "message": bounded_text(message, 4096), "pid": std::process::id(),
            "platform": if cfg!(windows) { "win32" } else { std::env::consts::OS },
            "arch": if cfg!(target_arch = "x86_64") { "x64" } else { std::env::consts::ARCH },
            "version": self.version, "uptimeSeconds": self.started.elapsed().as_secs(),
            "activeSessionCount": -1,
        });
        if let Some(stack) = stack {
            entry["stack"] = json!(bounded_text(stack, 16384));
        }
        if let Some(extra) = extra {
            entry["extra"] = extra;
        }
        let mut line = entry.to_string();
        if line.len() >= ENTRY_LIMIT {
            entry.as_object_mut().unwrap().remove("extra");
            line = entry.to_string();
        }
        let _ = fs::create_dir_all(&self.directory);
        let name = format!("crash-{}.log", chrono::Local::now().format("%Y-%m-%d"));
        let _ = append_bounded(&self.directory.join(name), &line);
    }

    fn list(&self) -> Value {
        let mut files = Vec::new();
        for path in log_paths(&self.directory) {
            let Some((name, date)) = path
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| Some((name, log_date(name)?)))
            else {
                continue;
            };
            let Ok(file) = File::open(&path) else {
                continue;
            };
            let Ok(info) = file.metadata() else { continue };
            let mut reader = BufReader::new(file.take(FILE_LIMIT as u64));
            let mut count = 0;
            while let Ok(buffer) = reader.fill_buf() {
                if buffer.is_empty() {
                    break;
                }
                count += buffer.iter().filter(|byte| **byte == b'\n').count();
                let length = buffer.len();
                reader.consume(length);
            }
            files.push(
                json!({"fileName": name, "date": date, "size": info.len(), "entryCount": count}),
            );
        }
        files.sort_unstable_by(|left, right| right["date"].as_str().cmp(&left["date"].as_str()));
        json!(files)
    }

    fn read(&self, name: &str) -> Value {
        let Some(date) = log_date(name) else {
            return json!([]);
        };
        if date.len() != 10
            || date.bytes().enumerate().any(|(index, byte)| {
                if matches!(index, 4 | 7) {
                    byte != b'-'
                } else {
                    !byte.is_ascii_digit()
                }
            })
        {
            return json!([]);
        }
        let path = self.directory.join(name);
        if !fs::symlink_metadata(&path).is_ok_and(|info| info.is_file()) {
            return json!([]);
        }
        let Ok(bytes) = file_tail(&path, TAIL_LIMIT) else {
            return json!([]);
        };
        let contents = String::from_utf8_lossy(&bytes);
        let mut entries: Vec<Value> = contents
            .lines()
            .rev()
            .filter(|line| !line.is_empty())
            .take(500)
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        entries.reverse();
        json!(entries)
    }

    fn diagnostic(&self, payload: &Value) -> Value {
        let source = payload["source"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("renderer-diagnostic");
        let message = payload["message"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .unwrap_or("diagnostic");
        if source == "terminal-perf" && message.starts_with("[Netcatty Terminal Perf]") {
            let dir = std::env::var_os("NETCATTY_TERMINAL_PERF_LOG_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| self.directory.with_file_name("terminal-perf"));
            let name = format!(
                "terminal-perf-{}.log",
                chrono::Local::now().format("%Y-%m-%d")
            );
            if fs::create_dir_all(&dir).is_ok() {
                let _ = append_bounded(&dir.join(name), message);
            }
            if ["NETCATTY_TERMINAL_PERF_DEBUG", "NETCATTY_TERMINAL_DEBUG"]
                .iter()
                .any(|key| std::env::var(key).as_deref() == Ok("1"))
            {
                println!("{message}");
            }
        } else {
            self.capture(source, message, None, payload.get("extra").cloned());
        }
        json!({"success": true})
    }
}

#[tauri::command]
pub async fn crash_log(
    window: WebviewWindow,
    operation: String,
    payload: Value,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if operation != "diagnostic" {
            window.state::<crate::app_lock::AppLock>().require_unlocked()?;
        }
        let managed = window.state::<CrashLogs>();
        let logs = &managed.0;
        if operation == "diagnostic" {
            return Ok(logs.diagnostic(&payload));
        }
        let _guard = logs.output.lock().map_err(|error| error.to_string())?;
        match operation.as_str() {
            "list" => Ok(logs.list()),
            "read" => Ok(logs.read(payload.as_str().unwrap_or_default())),
            "clear" => Ok(json!({"deletedCount": log_paths(&logs.directory).filter(|path| fs::remove_file(path).is_ok()).count()})),
            "open" => Ok(json!({"success": fs::create_dir_all(&logs.directory)
                .and_then(|()| crate::open_file::open_default(&logs.directory)).is_ok()})),
            _ => Err("Unknown crash log operation".into()),
        }
    }).await.map_err(|error| error.to_string())?
}
