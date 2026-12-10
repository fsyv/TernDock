use std::{
    collections::HashMap,
    fs::{self, File},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
};

use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};
use uuid::Uuid;

use super::{InstalledPlugin, Plugins, array, field, permissions::declarations};
use crate::{
    app_lock::AppLock,
    dialogs::{self, Filter, Options},
};

const INLINE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_BYTES: u64 = 64 * 1024 * 1024;

type Handles = HashMap<Uuid, Handle>;

#[derive(Default)]
pub(super) struct Files(Mutex<Handles>);

struct Handle {
    plugin: String,
    runtime: String,
    path: PathBuf,
    staging: Option<(tempfile::NamedTempFile, u64)>,
}

impl Files {
    pub(super) fn close(&self, id: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, handle| id.is_some_and(|id| handle.plugin != id));
    }
}

fn validate(method: &str, request: &Value) -> Result<(), String> {
    const DEFS: [(&str, &str); 8] = [
        ("ui.openFile", "HostOpenFileRequest"),
        ("ui.saveFile", "HostSaveFileRequest"),
        ("ui.readFileHandle", "HostFileHandleReadRequest"),
        ("ui.writeFileHandle", "HostFileHandleWriteRequest"),
        ("ui.closeFileHandle", "HostFileHandleCloseRequest"),
        ("ui.bindFileHandle", "HostFileHandleBindRequest"),
        ("ui.reopenFileHandle", "HostFileHandleReopenRequest"),
        ("ui.revokeFileBinding", "HostFileHandleRevokeRequest"),
    ];
    type Validators = HashMap<&'static str, jsonschema::Validator>;
    static SCHEMA: OnceLock<Result<Validators, String>> = OnceLock::new();
    let validators = SCHEMA
        .get_or_init(|| {
            let base = crate::plugins::package::contract_schema()?;
            DEFS.into_iter()
                .map(|(method, name)| {
                    let mut schema = base.clone();
                    schema["$ref"] = json!(format!("#/$defs/{name}"));
                    let validator = jsonschema::draft202012::options()
                        .offline()
                        .should_validate_formats(true)
                        .build(&schema)
                        .map_err(|error| error.to_string())?;
                    Ok((method, validator))
                })
                .collect()
        })
        .as_ref()
        .map_err(Clone::clone)?;
    validators
        .get(method)
        .filter(|validator| validator.is_valid(request))
        .ok_or_else(|| "Host file request violates the plugin contract".to_owned())?;
    Ok(())
}

fn options(method: &str, request: &Value) -> Options {
    let filters: Vec<_> = array(&request["filters"])
        .iter()
        .map(|filter| {
            let extensions = array(&filter["extensions"])
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>();
            Filter::new(filter["name"].as_str().unwrap_or_default(), &extensions)
        })
        .collect();
    if method == "ui.saveFile" {
        Options::save_file(
            PathBuf::from(request["defaultName"].as_str().unwrap_or_default()),
            filters,
        )
        .with_title(request["title"].as_str().unwrap_or("Save File"))
    } else {
        Options::open_file(
            request["title"].as_str().unwrap_or("Open File"),
            PathBuf::new(),
            filters,
        )
    }
}

impl Plugins {
    pub(super) async fn file_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let empty = json!({});
        let request = if request.is_null() && matches!(method, "ui.openFile" | "ui.saveFile") {
            &empty
        } else {
            request
        };
        validate(method, request)?;
        if !declarations(plugin).any(|(name, resources)| {
            name == "ui.interact"
                && (resources.is_empty() || resources.iter().any(|resource| resource == "*"))
        }) {
            return Err("Plugin permission is undeclared: ui.interact".into());
        }
        let revision = self.permissions.revision(plugin);
        let mode = self.read_values(&self.file(plugin, "permissions"))?;
        if mode.get("ui.interact").is_some_and(|mode| mode == "deny") {
            return Err("Plugin permission is disabled".into());
        }
        let chosen = if matches!(method, "ui.openFile" | "ui.saveFile") {
            let window = app
                .get_webview_window("main")
                .ok_or("Host file dialog window is unavailable")?;
            if !window.is_visible().unwrap_or(false) || !window.is_focused().unwrap_or(false) {
                return Err("Host file dialogs require the focused main window".into());
            }
            let choice = dialogs::select_path(window, options(method, request)).await?;
            if choice.is_none() {
                return Ok(json!({"cancelled": true}));
            }
            choice
        } else {
            None
        };
        let (app, plugin, runtime, method, request) = (
            app.clone(),
            plugin.clone(),
            runtime.to_owned(),
            method.to_owned(),
            request.clone(),
        );
        tauri::async_runtime::spawn_blocking(move || {
            let host = app.state::<Plugins>();
            let active = || {
                app.state::<AppLock>().require_unlocked()?;
                if app.get_webview_window(&runtime).is_none()
                    || host.permissions.revision(&plugin) != revision
                    || !host.store.get(&plugin.id)?.is_some_and(|current| {
                        current.enabled && current.archive_sha256 == plugin.archive_sha256
                    })
                {
                    return Err("Plugin file access has been revoked".into());
                }
                Ok(())
            };
            active()?;
            let result =
                host.run_file_request(&plugin, &runtime, &method, &request, chosen, &active)?;
            active()?;
            Ok(result)
        })
        .await
        .map_err(|error| error.to_string())?
    }

    fn run_file_request(
        &self,
        plugin: &InstalledPlugin,
        runtime: &str,
        method: &str,
        request: &Value,
        chosen: Option<PathBuf>,
        active: &impl Fn() -> Result<(), String>,
    ) -> Result<Value, String> {
        let mut handles = self.files.0.lock().map_err(super::error)?;
        if let Some(path) = chosen {
            let name = path
                .file_name()
                .ok_or("Selected file has no name")?
                .to_string_lossy();
            if method == "ui.openFile" {
                let result = open_payload(&path, request)?;
                active()?;
                return insert(
                    &mut handles,
                    plugin,
                    runtime,
                    path,
                    result,
                    "cancelled",
                    false,
                );
            }
            let data = (!request["deferredWrite"].as_bool().unwrap_or(false))
                .then(|| request["data"].as_str())
                .flatten();
            let mut handle = Handle {
                plugin: plugin.id.clone(),
                runtime: runtime.into(),
                path: path.clone(),
                staging: None,
            };
            check_slots(&handles, runtime)?;
            let size = if let Some(text) = data {
                let bytes = decode(text, request["encoding"].as_str())?;
                let reply = write(&mut handle, &bytes, false, true, active)?;
                reply["totalSize"].as_u64().unwrap_or_default()
            } else {
                0
            };
            let id = Uuid::new_v4();
            handles.insert(id, handle);
            return Ok(json!({"cancelled": false, "name": name, "size": size, "handleId": id}));
        }
        if matches!(method, "ui.reopenFileHandle" | "ui.revokeFileBinding") {
            let _io = self.io.lock().unwrap();
            let path = self.file(plugin, "file-bindings");
            let mut values = self.read_values(&path)?;
            let token = binding_hash(field(request, "bindingToken")?);
            if method == "ui.revokeFileBinding" {
                let revoked = values.remove(&token).is_some();
                if revoked {
                    self.write_values(&path, &values)?;
                }
                return Ok(json!({"revoked": revoked}));
            }
            let Some(file) = values
                .get(&token)
                .and_then(|record| record.as_str())
                .map(PathBuf::from)
            else {
                return Ok(json!({"found": false}));
            };
            if !fs::metadata(&file).is_ok_and(|metadata| metadata.is_file()) {
                return Ok(json!({"found": false}));
            }
            let payload = open_payload(&file, request)?;
            return insert(&mut handles, plugin, runtime, file, payload, "found", true);
        }
        let id =
            Uuid::parse_str(field(request, "handleId")?).map_err(|_| "File handle is invalid")?;
        let handle = handles
            .get_mut(&id)
            .filter(|handle| handle.plugin == plugin.id && handle.runtime == runtime);
        if method == "ui.closeFileHandle" {
            if handle.is_some() {
                handles.remove(&id);
            }
            return Ok(Value::Null);
        }
        let handle = handle.ok_or("File handle is invalid or closed")?;
        match method {
            "ui.readFileHandle" => read(&handle.path, request),
            "ui.writeFileHandle" => {
                let bytes = decode(field(request, "data")?, request["encoding"].as_str())?;
                write(
                    handle,
                    &bytes,
                    request["mode"] == "append",
                    request["commit"] != false,
                    active,
                )
            }
            "ui.bindFileHandle" => {
                let _io = self.io.lock().unwrap();
                let bytes = ring::rand::generate::<[u8; 24]>(&ring::rand::SystemRandom::new())
                    .map_err(|_| "Could not issue file binding")?
                    .expose();
                let token = format!("fb_{}", URL_SAFE_NO_PAD.encode(bytes));
                let path = self.file(plugin, "file-bindings");
                let mut values = self.read_values(&path)?;
                if values.len() >= 128 {
                    return Err("Too many retained file bindings".into());
                }
                values.insert(binding_hash(&token), json!(handle.path));
                self.write_values(&path, &values)?;
                Ok(
                    json!({"bindingToken": token, "name": handle.path.file_name().unwrap_or_default().to_string_lossy()}),
                )
            }
            _ => Err("Unknown plugin file operation".into()),
        }
    }
}

fn binding_hash(token: &str) -> String {
    ring::digest::digest(&ring::digest::SHA256, token.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn check_slots(handles: &Handles, runtime: &str) -> Result<(), String> {
    if handles.len() >= 64
        || handles
            .values()
            .filter(|entry| entry.runtime == runtime)
            .count()
            >= 16
    {
        return Err("Too many open file handles".into());
    }
    Ok(())
}

fn insert(
    handles: &mut Handles,
    plugin: &InstalledPlugin,
    runtime: &str,
    path: PathBuf,
    mut payload: Value,
    field: &str,
    value: bool,
) -> Result<Value, String> {
    check_slots(handles, runtime)?;
    let id = Uuid::new_v4();
    payload["handleId"] = json!(id);
    payload[field] = json!(value);
    handles.insert(
        id,
        Handle {
            plugin: plugin.id.clone(),
            runtime: runtime.into(),
            path,
            staging: None,
        },
    );
    Ok(payload)
}

fn encoding(request: &Value, key: &str) -> &'static str {
    if request[key] == "utf8" {
        "utf8"
    } else {
        "base64"
    }
}

fn encoded(bytes: &[u8], encoding: &str) -> String {
    if encoding == "utf8" {
        String::from_utf8_lossy(bytes).into_owned()
    } else {
        STANDARD.encode(bytes)
    }
}

fn decode(text: &str, encoding: Option<&str>) -> Result<Vec<u8>, String> {
    if encoding == Some("base64") {
        STANDARD.decode(text).map_err(super::error)
    } else {
        Ok(text.as_bytes().to_vec())
    }
}

fn open_payload(path: &Path, request: &Value) -> Result<Value, String> {
    let file = File::open(path).map_err(super::error)?;
    let metadata = file.metadata().map_err(super::error)?;
    let limit = request["maxBytes"]
        .as_u64()
        .unwrap_or(MAX_BYTES)
        .min(MAX_BYTES);
    if !metadata.is_file() {
        return Err("Selected path is not a regular file".into());
    }
    if metadata.len() > limit {
        return Err(format!("Selected file exceeds the {limit} byte limit"));
    }
    let encoding = encoding(request, "readAs");
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let mut payload = json!({"name": name, "size": metadata.len(), "encoding": encoding, "streamed": metadata.len() > INLINE_BYTES});
    if metadata.len() <= INLINE_BYTES {
        let mut data = Vec::new();
        file.take(INLINE_BYTES.min(limit) + 1)
            .read_to_end(&mut data)
            .map_err(super::error)?;
        if data.len() as u64 > INLINE_BYTES.min(limit) {
            return Err("Selected file changed during read".into());
        }
        payload["size"] = json!(data.len());
        payload["data"] = json!(encoded(&data, encoding));
    }
    Ok(payload)
}

fn read(path: &Path, request: &Value) -> Result<Value, String> {
    let mut file = File::open(path).map_err(super::error)?;
    let metadata = file.metadata().map_err(super::error)?;
    if !metadata.is_file() || metadata.len() > MAX_BYTES {
        return Err("File handle target is unavailable or too large".into());
    }
    let offset = request["offset"].as_u64().unwrap_or_default();
    let length = request["length"]
        .as_u64()
        .unwrap_or(INLINE_BYTES)
        .min(4 * 1024 * 1024)
        .min(metadata.len().saturating_sub(offset));
    let mut data = Vec::with_capacity(length as usize);
    if length > 0 {
        file.seek(SeekFrom::Start(offset)).map_err(super::error)?;
        file.take(length)
            .read_to_end(&mut data)
            .map_err(super::error)?;
    }
    let encoding = encoding(request, "encoding");
    Ok(
        json!({"data": encoded(&data, encoding), "encoding": encoding, "bytesRead": data.len(),
        "totalSize": metadata.len(), "eof": offset.saturating_add(data.len() as u64) >= metadata.len()}),
    )
}

fn write(
    handle: &mut Handle,
    bytes: &[u8],
    append: bool,
    commit: bool,
    active: &impl Fn() -> Result<(), String>,
) -> Result<Value, String> {
    let (mut temp, size) = if append {
        handle
            .staging
            .take()
            .ok_or("Append write requires an open replace transaction")?
    } else {
        handle.staging = None;
        let parent = handle
            .path
            .parent()
            .ok_or("File destination has no parent directory")?;
        (
            tempfile::Builder::new()
                .prefix(".netcatty-plugin-")
                .tempfile_in(parent)
                .map_err(super::error)?,
            0,
        )
    };
    let total = size + bytes.len() as u64;
    if total > MAX_BYTES {
        return Err("File write exceeds the maximum size limit".into());
    }
    temp.write_all(bytes).map_err(super::error)?;
    if commit {
        temp.as_file().sync_all().map_err(super::error)?;
        active()?;
        temp.persist(&handle.path).map_err(super::error)?;
    } else {
        handle.staging = Some((temp, total));
    }
    Ok(json!({"bytesWritten": bytes.len(), "totalSize": total, "committed": commit}))
}
