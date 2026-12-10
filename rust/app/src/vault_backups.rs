use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use icu_collator::{Collator, CollatorBorrowed};
use icu_locale_core::Locale;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

mod preview;

const FILE_PREFIX: &str = "vault-backup-";
const MAX_COMPRESSED: usize = 25 * 1024 * 1024;
const MAX_PAYLOAD: usize = 128 * 1024 * 1024;
const MAX_RECORD: usize = MAX_COMPRESSED * 2;
const STORAGE_UNAVAILABLE: &str = "Secure storage is unavailable on this platform; vault backups cannot be created or read safely.";

#[derive(Default)]
pub struct VaultBackups(Mutex<i64>);

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub enum Request {
    Capabilities,
    Create {
        options: Box<CreateOptions>,
        locale: String,
    },
    List,
    Read {
        id: Option<String>,
    },
    Trim {
        #[serde(rename = "maxCount")]
        max_count: Value,
    },
    Clear,
    OpenDir,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CreateOptions {
    #[serde(default)]
    payload: Value,
    #[serde(default)]
    reason: Value,
    #[serde(default)]
    sync_data_version: Value,
    #[serde(default)]
    source_app_version: Value,
    #[serde(default)]
    target_app_version: Value,
    #[serde(default)]
    max_count: Value,
}

#[tauri::command]
pub async fn vault_backup(window: WebviewWindow, request: Request) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let app = window.app_handle().clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|error| error.to_string())?
            .join("vault-backups");
        let backups = app.state::<VaultBackups>();
        let mut last_created_at = backups.0.lock().unwrap();
        app.state::<crate::app_lock::AppLock>().require_unlocked()?;
        let clear = matches!(request, Request::Clear);
        let outcome = operate(&app, &dir, &mut last_created_at, request);
        drop(last_created_at);
        if clear || outcome.as_ref().is_ok_and(|(_, changed)| *changed) {
            let _ = app.emit("netcatty:vaultBackups:changed", ());
        }
        outcome.map(|(value, _)| value)
    })
    .await
    .map_err(|error| error.to_string())?;
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    result
}

fn operate(
    app: &AppHandle,
    dir: &Path,
    last_created_at: &mut i64,
    request: Request,
) -> Result<(Value, bool), String> {
    let io_error = |error: io::Error| error.to_string();
    let unchanged = |value| Ok((value, false));
    match request {
        Request::Capabilities => unchanged(json!({"encryptionAvailable": available(app)})),
        Request::Create { options, locale } => create(app, dir, last_created_at, *options, &locale),
        Request::List => unchanged(Value::Array(
            records(dir)
                .map_err(io_error)?
                .into_iter()
                .map(|entry| entry.summary)
                .collect(),
        )),
        Request::Read { id } => {
            let id = id
                .filter(|id| !id.is_empty())
                .ok_or("Missing vault backup id.")?;
            let entry = records(dir)
                .map_err(io_error)?
                .into_iter()
                .find(|entry| entry.summary["id"].as_str() == Some(&id))
                .ok_or("Vault backup not found.")?;
            let record = read_record(&entry.path)?;
            if record["id"].as_str() != Some(&id) {
                return Err("Vault backup not found.".into());
            }
            let payload = decode(app, &record)?;
            unchanged(json!({ "backup": summary(&record), "payload": payload }))
        }
        Request::Trim { max_count } => {
            let (deleted, kept) = trim(&records(dir).map_err(io_error)?, retention(&max_count));
            Ok((
                json!({ "deletedCount": deleted, "keptCount": kept }),
                deleted > 0,
            ))
        }
        Request::Clear => unchanged(json!({ "deletedCount": clear(dir)? })),
        Request::OpenDir => {
            fs::create_dir_all(dir).map_err(io_error)?;
            crate::open_file::open_default(dir).map_err(io_error)?;
            unchanged(json!({ "success": true, "path": dir }))
        }
    }
}

fn available(app: &AppHandle) -> bool {
    crate::credentials::protect(app, "netcatty").is_ok_and(|result| result.is_some())
}

fn create(
    app: &AppHandle,
    dir: &Path,
    last_created_at: &mut i64,
    options: CreateOptions,
    locale: &str,
) -> Result<(Value, bool), String> {
    let payload = options.payload;
    if !payload.is_object() {
        return Err("Missing vault backup payload.".into());
    }
    let compressed = compress(&payload)?;
    if !available(app) {
        return Err(STORAGE_UNAVAILABLE.into());
    }
    let existing = records(dir).map_err(|error| error.to_string())?;
    let fingerprint = fingerprint(&payload, locale)?;
    if let Some(latest) = existing
        .first()
        .filter(|entry| entry.summary["fingerprint"].as_str() == Some(&fingerprint))
    {
        return Ok((json!({ "created": false, "backup": latest.summary }), false));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let created_at = chrono::Utc::now()
        .timestamp_millis()
        .max(last_created_at.saturating_add(1));
    let encrypted = crate::credentials::protect(app, &STANDARD.encode(compressed))?
        .ok_or(STORAGE_UNAVAILABLE)?;
    let payload_data = encrypted
        .strip_prefix(crate::credentials::PREFIX)
        .ok_or(STORAGE_UNAVAILABLE)?;
    let mut record = json!({
        "formatVersion": 1,
        "id": id,
        "createdAt": created_at,
        "reason": if options.reason.as_str() == Some("app_version_change") { "app_version_change" } else { "before_restore" },
        "fingerprint": fingerprint,
        "preview": preview::build_preview(&payload),
        "payloadEncoding": "safeStorage-gzip-v1",
        "payloadData": payload_data,
    });
    if let Some(version) = options
        .sync_data_version
        .as_f64()
        .filter(|version| *version >= 1.0)
    {
        record["syncDataVersion"] = json!(version.floor() as u64);
    }
    if let Some(version) = sanitized_version(&options.source_app_version) {
        record["sourceAppVersion"] = json!(version);
    }
    if let Some(version) = sanitized_version(&options.target_app_version) {
        record["targetAppVersion"] = json!(version);
    }
    let path = dir.join(format!("{FILE_PREFIX}{created_at}-{id}.json"));
    app.state::<crate::app_lock::AppLock>().require_unlocked()?;
    write_record(dir, &path, &record).map_err(|error| error.to_string())?;
    *last_created_at = created_at;
    trim(&existing, retention(&options.max_count) - 1);
    Ok((json!({ "created": true, "backup": summary(&record) }), true))
}

fn sanitized_version(value: &Value) -> Option<&str> {
    let value = value.as_str()?.trim();
    (!value.is_empty()
        && value.len() <= 64
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._+-".contains(&c)))
    .then_some(value)
}

fn retention(value: &Value) -> usize {
    let number = match value {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse().ok(),
        Value::Bool(true) => Some(1.0),
        _ => None,
    };
    number
        .filter(|value| value.is_finite() && *value > 0.0)
        .map_or(20, |value| value.floor().clamp(1.0, 100.0) as usize)
}

fn summary(record: &Value) -> Value {
    Value::Object(
        [
            "id",
            "createdAt",
            "reason",
            "syncDataVersion",
            "sourceAppVersion",
            "targetAppVersion",
            "preview",
            "fingerprint",
        ]
        .into_iter()
        .filter_map(|key| {
            record
                .get(key)
                .map(|value| (key.to_string(), value.clone()))
        })
        .collect(),
    )
}

fn fingerprint(payload: &Value, locale: &str) -> Result<String, String> {
    let preferences = locale.parse::<Locale>().map(Into::into).unwrap_or_default();
    let collator =
        Collator::try_new(preferences, Default::default()).map_err(|error| error.to_string())?;
    let value = normalize(payload, &collator, true);
    let bytes = serde_json::to_vec(&value).map_err(|error| error.to_string())?;
    let digest = ring::digest::digest(&ring::digest::SHA256, &bytes);
    Ok(digest
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn normalize(value: &Value, collator: &CollatorBorrowed<'_>, is_root: bool) -> Value {
    match value {
        Value::Array(values) => Value::Array(
            values
                .iter()
                .map(|value| normalize(value, collator, false))
                .collect(),
        ),
        Value::Object(values) => {
            let mut entries: Vec<_> = values
                .iter()
                .filter(|(key, _)| key.as_str() != "__proto__")
                .collect();
            entries.sort_by(|(a, _), (b, _)| match (array_index(a), array_index(b)) {
                (Some(a), Some(b)) => a.cmp(&b),
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => collator.compare(a, b),
            });
            let mut normalized = Map::with_capacity(entries.len());
            for (key, value) in entries {
                let value = if is_root && key == "syncedAt" {
                    0.into()
                } else {
                    normalize(value, collator, false)
                };
                normalized.insert(key.to_owned(), value);
            }
            Value::Object(normalized)
        }
        _ => value.clone(),
    }
}

fn array_index(key: &str) -> Option<u32> {
    let index: u32 = key.parse().ok()?;
    (index != u32::MAX && index.to_string() == key).then_some(index)
}

fn compress(value: &Value) -> Result<Vec<u8>, String> {
    let raw = serde_json::to_vec(value).map_err(|error| error.to_string())?;
    if raw.len() > MAX_PAYLOAD {
        return Err(too_large(raw.len()));
    }
    let gzip = || -> io::Result<_> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&raw)?;
        encoder.finish()
    };
    let data = gzip().map_err(|error| error.to_string())?;
    if data.len() > MAX_COMPRESSED {
        return Err(too_large(data.len()));
    }
    Ok(data)
}

fn too_large(size: usize) -> String {
    format!("Vault backup payload exceeds maximum allowed size ({size} > {MAX_COMPRESSED}).")
}

fn decode(app: &AppHandle, record: &Value) -> Result<Value, String> {
    let stored = record["payloadData"]
        .as_str()
        .ok_or("Invalid vault backup payload.")?;
    let decrypt = || {
        if !available(app) {
            return Err(STORAGE_UNAVAILABLE.into());
        }
        crate::credentials::unprotect(app, &format!("{}{stored}", crate::credentials::PREFIX))
            .ok_or_else(|| "VAULT_BACKUP_DECRYPT_FAILED".to_string())
    };
    let raw = match record["payloadEncoding"].as_str() {
        Some("plain-json-v1") => stored.as_bytes().to_vec(),
        Some("safeStorage-v1") => decrypt()?.into_bytes(),
        Some("safeStorage-gzip-v1") => {
            let compressed = STANDARD
                .decode(decrypt()?)
                .map_err(|error| error.to_string())?;
            let mut raw = Vec::new();
            MultiGzDecoder::new(compressed.as_slice())
                .take((MAX_PAYLOAD + 1) as u64)
                .read_to_end(&mut raw)
                .map_err(|error| error.to_string())?;
            if raw.len() > MAX_PAYLOAD {
                return Err(too_large(raw.len()));
            }
            raw
        }
        encoding => {
            return Err(format!(
                "Unsupported vault backup encoding: {}",
                encoding.unwrap_or("undefined")
            ));
        }
    };
    serde_json::from_slice(&raw).map_err(|error| error.to_string())
}

struct Entry {
    path: PathBuf,
    summary: Value,
}

fn records(dir: &Path) -> io::Result<Vec<Entry>> {
    fs::create_dir_all(dir)?;
    let mut records = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(FILE_PREFIX)
            || !name.ends_with(".json")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        match read_record(&entry.path()) {
            Ok(record) => records.push(Entry {
                path: entry.path(),
                summary: summary(&record),
            }),
            Err(error) => eprintln!(
                "Failed to read vault backup {}: {error}",
                entry.path().display()
            ),
        }
    }
    records.sort_by(|a, b| {
        let date = |entry: &Entry| entry.summary["createdAt"].as_i64().unwrap_or(0);
        date(b)
            .cmp(&date(a))
            .then_with(|| b.summary["id"].as_str().cmp(&a.summary["id"].as_str()))
    });
    Ok(records)
}

fn read_record(path: &Path) -> Result<Value, String> {
    let input = fs::File::open(path).map_err(|error| error.to_string())?;
    let size = input.metadata().map_err(|error| error.to_string())?.len() as usize;
    if size > MAX_RECORD {
        return Err(too_large(size));
    }
    let mut bytes = Vec::new();
    input
        .take((MAX_RECORD + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() > MAX_RECORD {
        return Err(too_large(bytes.len()));
    }
    let record: Value = serde_json::from_slice(&bytes).map_err(|error| error.to_string())?;
    if !record["id"].is_string() {
        return Err("Invalid vault backup record.".into());
    }
    Ok(record)
}

fn write_record(dir: &Path, path: &Path, record: &Value) -> io::Result<()> {
    let mut file = tempfile::Builder::new()
        .prefix(FILE_PREFIX)
        .suffix(".json.tmp-write")
        .tempfile_in(dir)?;
    serde_json::to_writer_pretty(&mut file, record)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    if let Err(error) = sync_dir(dir) {
        eprintln!("Failed to sync vault backup directory: {error}");
    }
    Ok(())
}

fn trim(entries: &[Entry], keep: usize) -> (usize, usize) {
    let mut deleted = 0;
    for entry in entries.iter().skip(keep) {
        match fs::remove_file(&entry.path) {
            Ok(()) => deleted += 1,
            Err(error) => eprintln!(
                "Failed to remove vault backup {}: {error}",
                entry.path.display()
            ),
        }
    }
    (deleted, entries.len().min(keep))
}

fn clear(dir: &Path) -> Result<usize, String> {
    let io_error = |error: io::Error| error.to_string();
    fs::create_dir_all(dir).map_err(io_error)?;
    let mut deleted = 0;
    let mut failed = 0;
    for entry in fs::read_dir(dir).map_err(io_error)? {
        let entry = entry.map_err(io_error)?;
        let kind = entry.file_type().map_err(io_error)?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !(kind.is_file() || kind.is_symlink())
            || !name.starts_with(FILE_PREFIX)
            || !(name.ends_with(".json") || name.contains(".json.tmp-"))
        {
            continue;
        }
        match fs::remove_file(entry.path()) {
            Ok(()) => deleted += 1,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(_) => failed += 1,
        }
    }
    sync_dir(dir).map_err(io_error)?;
    if failed > 0 {
        return Err(format!("Could not delete {failed} vault backup file(s)."));
    }
    Ok(deleted)
}

fn sync_dir(_dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    fs::File::open(_dir)?.sync_all()?;
    Ok(())
}
