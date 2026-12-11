use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::Instant,
};

use chrono::{DateTime, TimeDelta, Utc};
use regex::Regex;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

use super::InstalledPlugin;
use crate::{
    app_lock::AppLock,
    dialogs::{Options, select_path},
    open_file::open_default,
};

const MAX_FILE: u64 = 1024 * 1024;
const MAX_LINE: usize = 16 * 1024;
const RETENTION_DAYS: i64 = 7;
const FILE_COUNT: usize = 3;

pub(super) struct Logs {
    directory: PathBuf,
    preference: PathBuf,
    state: Mutex<State>,
}

#[derive(Default)]
struct State {
    saving: bool,
    verbose: bool,
    dropped: u64,
    errors: u64,
    per_plugin: HashMap<String, Rate>,
}

struct Rate {
    time: Instant,
    tokens: f64,
}

impl Logs {
    pub(super) fn load(root: &Path) -> Self {
        let directory = root.join("logs").join("host-v1");
        let preference = root.join("local-logging.json");
        let saving = File::open(&preference)
            .ok()
            .and_then(|file| serde_json::from_reader::<_, Value>(file.take(1024)).ok())
            .is_some_and(|saved| saved["saveToDisk"] == true);
        Self {
            directory,
            preference,
            state: Mutex::new(State {
                saving,
                ..State::default()
            }),
        }
    }

    pub(super) fn diagnostic(&self, plugin: &InstalledPlugin, params: &Value) {
        let mut state = self.state.lock().unwrap();
        if !state.saving || !state.verbose {
            return;
        }
        let rate = state.per_plugin.entry(plugin.id.clone()).or_insert(Rate {
            time: Instant::now(),
            tokens: 240.0,
        });
        rate.tokens = (rate.tokens + rate.time.elapsed().as_secs_f64() * 4.0).min(240.0);
        rate.time = Instant::now();
        if rate.tokens < 1.0 {
            state.dropped += 1;
            return;
        }
        rate.tokens -= 1.0;
        let level = params["level"]
            .as_str()
            .filter(|value| matches!(*value, "debug" | "info" | "warn" | "error"))
            .unwrap_or("info");
        let message = params["message"].as_str().unwrap_or("[INVALID MESSAGE]");
        let record = json!({"timestamp":Utc::now().to_rfc3339(), "recordType":"plugin-diagnostic", "trust":"plugin-authored-unverified",
            "pluginId":plugin.id, "pluginVersion":plugin.active_version, "archiveSha256":plugin.archive_sha256,
            "sourceId":plugin.source.id, "sourceKind":plugin.source.kind, "runtimeKind":"browser", "level":level,
            "droppedRecords":state.dropped, "writeErrors":state.errors,
            "diagnostic":{"message":clean(message,2048),"fields":redact(&params["fields"],0,&mut 4096)} });
        if self.append(&record).is_err() {
            state.dropped += 1;
            state.errors += 1;
        }
    }

    pub(super) async fn request(
        &self,
        window: WebviewWindow,
        op: &str,
        payload: &Value,
    ) -> Result<Value, String> {
        match op {
            "logConfigure" => {
                let saving = payload["saveToDisk"]
                    .as_bool()
                    .ok_or("Invalid plugin log settings")?;
                let verbose = payload["verbose"]
                    .as_bool()
                    .ok_or("Invalid plugin log settings")?;
                self.configure(saving, verbose).map_err(error)?;
            }
            "logOpen" => {
                fs::create_dir_all(&self.directory).map_err(error)?;
                open_default(&self.directory).map_err(error)?;
            }
            "logExport" => {
                let destination = select_path(
                    window.clone(),
                    Options::save_file("netcatty-plugin-logs.jsonl".into(), Vec::new())
                        .with_title("Export local plugin logs"),
                )
                .await?;
                if let Some(path) = destination {
                    window.state::<AppLock>().require_unlocked()?;
                    self.export(&path).map_err(error)?;
                }
            }
            "logClear" => {
                let (send, result) = tokio::sync::oneshot::channel();
                window.dialog().message("Delete the saved local audit and diagnostic files? The bounded security history in plugin permissions is kept.")
                    .title("Clear local plugin logs?").kind(MessageDialogKind::Warning)
                    .buttons(MessageDialogButtons::OkCancelCustom("Clear logs".into(), "Cancel".into()))
                    .show(move |confirm| { let _ = send.send(confirm); });
                if result.await.unwrap_or(false) {
                    window.state::<AppLock>().require_unlocked()?;
                    let _state = self.state.lock().unwrap();
                    for index in 0..FILE_COUNT {
                        remove(&self.file(index)).map_err(error)?;
                    }
                }
            }
            _ => {}
        }
        let state = self.state.lock().unwrap();
        Ok(
            json!({"saveToDisk":state.saving,"verbose":state.verbose,"droppedRecords":state.dropped,"writeErrors":state.errors,
            "pendingBytes":0,"maxBytes":MAX_FILE * FILE_COUNT as u64,"retentionDays":RETENTION_DAYS}),
        )
    }

    fn configure(&self, saving: bool, verbose: bool) -> std::io::Result<()> {
        let mut state = self.state.lock().unwrap();
        state.saving = false;
        state.verbose = false;
        let parent = self
            .preference
            .parent()
            .ok_or_else(|| std::io::Error::other("Plugin log preferences are unavailable"))?;
        fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut temp, &json!({"saveToDisk":saving}))?;
        temp.as_file().sync_all()?;
        temp.persist(&self.preference)
            .map_err(|error| error.error)?;
        if saving {
            self.prune()?;
        }
        state.saving = saving;
        state.verbose = saving && verbose;
        Ok(())
    }

    fn file(&self, index: usize) -> PathBuf {
        self.directory.join(if index == 0 {
            "runtime.jsonl".to_owned()
        } else {
            format!("runtime.{index}.jsonl")
        })
    }

    fn prune(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.directory)?;
        for index in 0..FILE_COUNT {
            let path = self.file(index);
            if let Some(bytes) = checked_len(&path)?
                && (bytes > MAX_FILE || !retained(&path)?)
            {
                remove(&path)?;
            }
        }
        Ok(())
    }

    fn append(&self, record: &Value) -> std::io::Result<()> {
        let mut bytes = serde_json::to_vec(record)?;
        bytes.push(b'\n');
        if bytes.len() > MAX_LINE {
            return Err(std::io::Error::other(
                "Plugin log entry exceeds its size limit",
            ));
        }
        self.prune()?;
        let active = self.file(0);
        if checked_len(&active)?.unwrap_or(0) + bytes.len() as u64 > MAX_FILE {
            remove(&self.file(FILE_COUNT - 1))?;
            for index in (0..FILE_COUNT - 1).rev() {
                let from = self.file(index);
                if checked_len(&from)?.is_some() {
                    fs::rename(from, self.file(index + 1))?;
                }
            }
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(active)?
            .write_all(&bytes)
    }

    fn export(&self, path: &Path) -> std::io::Result<()> {
        let _state = self.state.lock().unwrap();
        let folder = path
            .parent()
            .ok_or_else(|| std::io::Error::other("Invalid export destination"))?
            .canonicalize()?;
        if self
            .directory
            .canonicalize()
            .is_ok_and(|source| folder.starts_with(source))
        {
            return Err(std::io::Error::other(
                "Choose a destination outside the log folder",
            ));
        }
        let mut temp = tempfile::NamedTempFile::new_in(folder)?;
        for index in (0..FILE_COUNT).rev() {
            let file = self.file(index);
            if let Some(bytes) = checked_len(&file)? {
                if bytes > MAX_FILE {
                    return Err(std::io::Error::other("Unsafe plugin log file"));
                }
                if retained(&file)? {
                    std::io::copy(&mut File::open(file)?.take(MAX_FILE), &mut temp)?;
                }
            }
        }
        temp.as_file().sync_all()?;
        temp.persist(path).map_err(|error| error.error)?;
        Ok(())
    }
}

fn retained(file: &Path) -> std::io::Result<bool> {
    let mut bytes = Vec::new();
    File::open(file)?
        .take(MAX_LINE as u64)
        .read_to_end(&mut bytes)?;
    let record = bytes
        .iter()
        .position(|byte| *byte == b'\n')
        .and_then(|end| serde_json::from_slice::<Value>(&bytes[..end]).ok());
    Ok(record
        .and_then(|value| DateTime::parse_from_rfc3339(value["timestamp"].as_str()?).ok())
        .is_some_and(|date| {
            Utc::now().signed_duration_since(date) < TimeDelta::days(RETENTION_DAYS)
        }))
}

fn checked_len(file: &Path) -> std::io::Result<Option<u64>> {
    match fs::symlink_metadata(file) {
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink() => {
            Ok(Some(metadata.len()))
        }
        Ok(_) => Err(std::io::Error::other("Unsafe plugin log file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn remove(file: &Path) -> std::io::Result<()> {
    if checked_len(file)?.is_some() {
        fs::remove_file(file)?;
    }
    Ok(())
}

fn redact(value: &Value, depth: usize, remaining: &mut usize) -> Value {
    static SENSITIVE: OnceLock<Regex> = OnceLock::new();
    let sensitive = SENSITIVE.get_or_init(|| Regex::new("(?i)password|passwd|token|secret|api.?key|private.?key|credential|authorization|cookie|totp|otpauth|prompt|notes?|sql|results?|terminal|content|body|payload").unwrap());
    if depth >= 6 || *remaining == 0 {
        return json!("[TRUNCATED]");
    }
    *remaining = remaining.saturating_sub(16);
    match value {
        Value::String(value) => {
            let text = clean(value, (*remaining).min(2048));
            *remaining = remaining.saturating_sub(text.len());
            json!(text)
        }
        Value::Array(values) => json!(
            values
                .iter()
                .take(32)
                .map(|value| redact(value, depth + 1, remaining))
                .collect::<Vec<_>>()
        ),
        Value::Object(values) => Value::Object(
            values
                .iter()
                .take(32)
                .map(|(key, value)| {
                    let name = clean(key, 64);
                    *remaining = remaining.saturating_sub(name.len());
                    let value = if sensitive.is_match(key) {
                        json!("[REDACTED]")
                    } else {
                        redact(value, depth + 1, remaining)
                    };
                    (name, value)
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn clean(value: &str, limit: usize) -> String {
    value
        .chars()
        .take(limit)
        .map(|c| {
            if c.is_control() || matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}') {
                ' '
            } else {
                c
            }
        })
        .collect()
}

fn error(message: impl std::fmt::Display) -> String {
    message.to_string()
}
