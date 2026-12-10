mod files;

use std::{
    collections::{HashMap, HashSet},
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

use base64::{Engine, engine::general_purpose::STANDARD};
use cap_fs_ext::{DirExt, SystemTimeSpec};
use cap_std::fs::{File, Metadata, OpenOptions};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{
    app_lock::AppLock,
    dialogs::{self, Options as DialogOptions},
};

use self::files::{
    ACCESS_DENIED, COLLISION, DIRECTORY_NOT_EMPTY, Drive, Entry, INSUFFICIENT_RESOURCES,
    INVALID_PARAMETER, IS_DIRECTORY, MEDIA_WRITE_PROTECTED, NAME_INVALID, NAME_NOT_FOUND,
    NO_MORE_FILES, NO_SUCH_FILE, NOT_A_DIRECTORY, NOT_SUPPORTED, Status, UNSUCCESSFUL, allocation,
    attributes, file_time, map_error, parse_time, relative_path, sanitize_name, wildcard,
};

const MAX_HANDLES: usize = 256;
const MAX_READ_BYTES: usize = 2 * 1024 * 1024;

const SUPERSEDE: u32 = 0;
const OPEN: u32 = 1;
const CREATE: u32 = 2;
const OPEN_IF: u32 = 3;
const OVERWRITE: u32 = 4;
const OVERWRITE_IF: u32 = 5;

const DIRECTORY_FILE: u32 = 0x1;
const NON_DIRECTORY_FILE: u32 = 0x40;
const DELETE_ON_CLOSE: u32 = 0x1000;
const WRITE_DATA: u32 = 0x2;
const APPEND_DATA: u32 = 0x4;
const READ_ATTRIBUTES: u32 = 0x80;
const DELETE: u32 = 0x10000;
const SYNCHRONIZE: u32 = 0x100000;
const MAXIMUM_ALLOWED: u32 = 0x02000000;
const GENERIC_ALL: u32 = 0x10000000;
const GENERIC_WRITE: u32 = 0x40000000;

const BASIC: u32 = 4;
const STANDARD_INFO: u32 = 5;
const RENAME: u32 = 10;
const DISPOSITION: u32 = 13;
const ALLOCATION: u32 = 19;
const END_OF_FILE: u32 = 20;
const ATTRIBUTE_TAG: u32 = 35;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveConfig {
    device_id: Option<u32>,
    name: Option<String>,
    path: Option<String>,
    #[serde(default)]
    read_only: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Data {
    Encoded(String),
    Bytes(Vec<u8>),
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Request {
    op: String,
    device_id: u32,
    file_id: u32,
    completion_id: u32,
    path: Option<String>,
    desired_access: u32,
    create_disposition: Option<u32>,
    create_options: u32,
    offset: u64,
    length: Option<u64>,
    data: Option<Data>,
    initial_query: bool,
    information_class: u32,
    last_access_time: Option<Value>,
    last_write_time: Option<Value>,
    rename_target: Option<String>,
    replace_if_exists: bool,
    delete_on_close: Option<bool>,
    delete_pending: Option<bool>,
    eof_size: Option<u64>,
}

struct Handle {
    device_id: u32,
    path: PathBuf,
    file: Option<File>,
    read_only: bool,
    may_delete: bool,
    delete_on_close: bool,
    cursor: Option<std::vec::IntoIter<Entry>>,
}

impl Handle {
    fn metadata(&self, drive: &Drive) -> Result<Metadata, Status> {
        if let Some(file) = &self.file {
            return file.metadata().map_err(map_error);
        }
        drive.target(&self.path)?.metadata.ok_or(NO_SUCH_FILE)
    }
}

#[derive(Default)]
struct Session {
    drives: HashMap<u32, Drive>,
    handles: HashMap<u32, Handle>,
    last_file_id: u32,
}

impl Session {
    fn register(&mut self, configs: Vec<DriveConfig>) -> Value {
        let mut registered = Vec::new();
        let mut rejected = Vec::new();
        let mut retained = HashSet::new();
        for config in configs {
            let device = config.device_id.filter(|device| *device != 0);
            let path = config.path.as_deref().unwrap_or_default().trim();
            let Some(device) = device.filter(|_| !path.is_empty()) else {
                rejected.push(json!({"deviceId": config.device_id, "path": path, "reason": "Invalid deviceId or path"}));
                continue;
            };
            match Drive::open(Path::new(path), config.name.as_deref(), config.read_only) {
                Ok(drive) => {
                    if self
                        .drives
                        .get(&device)
                        .is_some_and(|previous| !previous.same_root(&drive))
                    {
                        self.handles.retain(|_, handle| handle.device_id != device);
                    }
                    registered.push(json!({
                        "deviceId": device, "name": drive.name, "path": drive.path, "readOnly": drive.read_only,
                    }));
                    retained.insert(device);
                    self.drives.insert(device, drive);
                }
                Err(error) => rejected
                    .push(json!({"deviceId": device, "path": path, "reason": error.to_string()})),
            }
        }
        self.handles
            .retain(|_, handle| retained.contains(&handle.device_id));
        self.drives.retain(|device, _| retained.contains(device));
        json!({ "ok": true, "registered": registered, "rejected": rejected })
    }

    fn operation(&mut self, req: &Request) -> Result<Value, Status> {
        if req.op == "reset" {
            self.handles.clear();
            return Ok(json!({}));
        }
        let drive = self.drives.get(&req.device_id);
        if req.op == "close" {
            self.close_handle(req.device_id, req.file_id);
            return Ok(json!({}));
        }
        let drive = drive.ok_or(NO_SUCH_FILE)?;
        if req.op == "create" {
            if self.handles.len() >= MAX_HANDLES {
                return Err(INSUFFICIENT_RESOURCES);
            }
            let (handle, information) = create(drive, req)?;
            loop {
                self.last_file_id = self.last_file_id.wrapping_add(1).max(1);
                if !self.handles.contains_key(&self.last_file_id) {
                    break;
                }
            }
            self.handles.insert(self.last_file_id, handle);
            return Ok(json!({ "fileId": self.last_file_id, "information": information }));
        }
        if req.op == "set_information" {
            if drive.read_only {
                return Err(MEDIA_WRITE_PROTECTED);
            }
            if req.information_class == RENAME {
                let handle = self
                    .handles
                    .get(&req.file_id)
                    .filter(|handle| handle.device_id == req.device_id)
                    .ok_or(NO_SUCH_FILE)?;
                let from = handle.path.clone();
                let to = rename(drive, handle, req)?;
                for entry in self
                    .handles
                    .values_mut()
                    .filter(|entry| entry.device_id == req.device_id)
                {
                    if let Ok(suffix) = entry.path.strip_prefix(&from) {
                        entry.path = if suffix.as_os_str().is_empty() {
                            to.clone()
                        } else {
                            to.join(suffix)
                        };
                    }
                }
                return Ok(json!({}));
            }
        }
        if req.op == "write" && drive.read_only {
            return Err(MEDIA_WRITE_PROTECTED);
        }
        if !matches!(
            req.op.as_str(),
            "read"
                | "write"
                | "query_directory"
                | "query_information"
                | "query_volume_information"
                | "set_information"
                | "flush"
                | "lock_control"
        ) {
            return Err(NOT_SUPPORTED);
        }
        let handle = self
            .handles
            .get_mut(&req.file_id)
            .filter(|handle| handle.device_id == req.device_id)
            .ok_or(NO_SUCH_FILE)?;
        match req.op.as_str() {
            "read" => read(handle, req),
            "write" => write(handle, req),
            "query_directory" => query_directory(drive, handle, req),
            "query_information" => query_information(drive, handle, req.information_class),
            "query_volume_information" => {
                files::volume_information(drive, req.device_id, req.information_class)
            }
            "set_information" => set_information(drive, handle, req),
            "flush" => {
                if !drive.read_only
                    && let Some(file) = &handle.file
                {
                    file.sync_data().map_err(map_error)?;
                }
                Ok(json!({}))
            }
            "lock_control" => Ok(json!({})),
            _ => Err(NOT_SUPPORTED),
        }
    }

    fn close_handle(&mut self, device: u32, file: u32) {
        if self
            .handles
            .get(&file)
            .is_none_or(|handle| handle.device_id != device)
        {
            return;
        }
        let handle = self.handles.remove(&file).unwrap();
        if !handle.delete_on_close || handle.path.as_os_str().is_empty() {
            return;
        }
        let Some(drive) = self.drives.get(&device).filter(|drive| !drive.read_only) else {
            return;
        };
        if self
            .handles
            .values()
            .any(|other| other.device_id == device && other.path == handle.path)
        {
            return;
        }
        // Closing the OS file first avoids sharing violations when it was opened on Windows.
        drop(handle.file);
        if let Ok(target) = drive.target(&handle.path)
            && let Some(metadata) = target.metadata
        {
            let _ = if target.symlink || !metadata.is_dir() {
                drive.root.remove_file(&target.entry)
            } else {
                drive.root.remove_dir(&target.entry)
            };
        }
    }
}

fn create(drive: &Drive, req: &Request) -> Result<(Handle, u32), Status> {
    let disposition = req
        .create_disposition
        .filter(|disposition| *disposition <= OVERWRITE_IF)
        .ok_or(INVALID_PARAMETER)?;
    let directory = req.create_options & DIRECTORY_FILE != 0;
    let non_directory = req.create_options & NON_DIRECTORY_FILE != 0;
    let delete = req.create_options & DELETE_ON_CLOSE != 0;
    if directory && (non_directory || !matches!(disposition, CREATE | OPEN | OPEN_IF))
        || delete && req.desired_access & DELETE == 0
    {
        return Err(INVALID_PARAMETER);
    }
    let path = relative_path(req.path.as_deref().unwrap_or_default())?;
    let target = drive.target(&path)?;
    let exists = target.metadata.is_some();
    let truncates = matches!(disposition, SUPERSEDE | OVERWRITE | OVERWRITE_IF);
    let creates = matches!(disposition, SUPERSEDE | CREATE | OPEN_IF | OVERWRITE_IF);
    let explicit_write =
        req.desired_access & (WRITE_DATA | APPEND_DATA | GENERIC_WRITE | DELETE) != 0;
    let max_allowed = req.desired_access & MAXIMUM_ALLOWED != 0;
    if drive.read_only
        && (delete
            || truncates
            || disposition == CREATE
            || (!exists && creates)
            || (explicit_write && !max_allowed))
    {
        return Err(MEDIA_WRITE_PROTECTED);
    }
    if delete && path.as_os_str().is_empty() {
        return Err(ACCESS_DENIED);
    }
    let mut handle = Handle {
        device_id: req.device_id,
        path,
        file: None,
        read_only: true,
        may_delete: !drive.read_only
            && req.desired_access & (DELETE | MAXIMUM_ALLOWED | GENERIC_ALL) != 0,
        delete_on_close: delete,
        cursor: None,
    };
    if let Some(metadata) = &target.metadata {
        if metadata.is_dir() {
            if non_directory {
                return Err(IS_DIRECTORY);
            }
            if !matches!(disposition, OPEN | OPEN_IF) {
                return Err(if handle.path.as_os_str().is_empty() {
                    ACCESS_DENIED
                } else {
                    COLLISION
                });
            }
            return Ok((handle, 1));
        }
        if !metadata.is_file() {
            return Err(ACCESS_DENIED);
        }
        if disposition == CREATE {
            return Err(COLLISION);
        }
        if directory {
            return Err(NOT_A_DIRECTORY);
        }
    } else {
        if !creates {
            // xrdp's FUSE attribute lookup maps STATUS_NO_SUCH_FILE to ENOENT.
            if disposition == OPEN && req.desired_access == READ_ATTRIBUTES | SYNCHRONIZE {
                return Err(NO_SUCH_FILE);
            }
            return Err(NAME_NOT_FOUND);
        }
        if directory {
            drive.root.create_dir(&target.entry).map_err(map_error)?;
            return Ok((handle, 2));
        }
    }
    let writable = !drive.read_only
        && (truncates
            || !exists
            || explicit_write
            || max_allowed
            || req.desired_access & GENERIC_ALL != 0);
    let mut flags = OpenOptions::new();
    flags.read(true).write(writable);
    if !exists {
        flags
            .create_new(disposition == CREATE)
            .create(disposition != CREATE);
    }
    let (file, writable) = match drive.root.open_with(&target.contents, &flags) {
        Ok(file) => (file, writable),
        Err(error)
            if exists
                && writable
                && max_allowed
                && !truncates
                && matches!(
                    files::error_status(&error),
                    ACCESS_DENIED | MEDIA_WRITE_PROTECTED
                ) =>
        {
            (drive.root.open(&target.contents).map_err(map_error)?, false)
        }
        Err(error) => return Err(map_error(error)),
    };
    if exists && truncates {
        file.set_len(0).map_err(map_error)?;
    }
    handle.read_only = !writable;
    handle.file = Some(file);
    Ok((
        handle,
        if !exists {
            2
        } else if disposition == SUPERSEDE {
            0
        } else if truncates {
            3
        } else {
            1
        },
    ))
}

fn read(handle: &mut Handle, req: &Request) -> Result<Value, Status> {
    let file = handle.file.as_mut().ok_or(IS_DIRECTORY)?;
    let length = req
        .length
        .ok_or(INVALID_PARAMETER)?
        .min(MAX_READ_BYTES as u64) as usize;
    let mut data = vec![0; length];
    if length > 0 {
        file.seek(SeekFrom::Start(req.offset)).map_err(map_error)?;
        let bytes = file.read(&mut data).map_err(map_error)?;
        data.truncate(bytes);
    }
    Ok(json!({ "data": STANDARD.encode(data) }))
}

fn write(handle: &mut Handle, req: &Request) -> Result<Value, Status> {
    let file = handle.file.as_mut().ok_or(IS_DIRECTORY)?;
    if handle.read_only {
        return Err(ACCESS_DENIED);
    }
    let decoded;
    let data: &[u8] = match &req.data {
        Some(Data::Encoded(data)) => {
            decoded = STANDARD.decode(data).map_err(|_| INVALID_PARAMETER)?;
            &decoded
        }
        Some(Data::Bytes(data)) => data,
        None => &[],
    };
    let count = if data.is_empty() {
        0
    } else {
        file.seek(SeekFrom::Start(req.offset)).map_err(map_error)?;
        file.write(data).map_err(map_error)?
    };
    Ok(json!({ "bytesWritten": count }))
}

fn directory_contents(drive: &Drive, handle: &Handle, query: &str) -> Result<Vec<Entry>, Status> {
    let normalized = query.replace('\\', "/");
    let query = normalized.trim_matches('/');
    let (prefix, pattern) = query.rsplit_once('/').unwrap_or(("", query));
    let pattern = if pattern.is_empty() { "*" } else { pattern };
    if pattern == ".." || normalized.contains([':', '\0']) {
        return Err(ACCESS_DENIED);
    }
    let prefix = relative_path(prefix)?;
    let location = if normalized.starts_with('/') && !query.is_empty() {
        prefix
    } else {
        handle.path.join(prefix)
    };
    let target = drive.target(&location)?;
    let metadata = target.metadata.ok_or(NO_SUCH_FILE)?;
    if !metadata.is_dir() {
        return Err(NOT_A_DIRECTORY);
    }
    let mut entries = Vec::new();
    if !location.as_os_str().is_empty() && wildcard(".", pattern) {
        entries.push(Entry::new(".".into(), &metadata, drive.read_only));
        let parent = drive
            .target(location.parent().unwrap_or(Path::new("")))?
            .metadata
            .unwrap_or(metadata);
        entries.push(Entry::new("..".into(), &parent, drive.read_only));
    }
    let mut names: Vec<String> = drive
        .root
        .read_dir(&target.contents)
        .map_err(map_error)?
        .filter_map(Result::ok)
        .filter_map(|entry| entry.file_name().into_string().ok())
        .collect();
    names.sort_by(|a, b| a.encode_utf16().cmp(b.encode_utf16()));
    for name in names.into_iter().filter(|name| wildcard(name, pattern)) {
        if let Ok(target) = drive.target(&location.join(&name))
            && let Some(metadata) = target.metadata
            && (metadata.is_file() || metadata.is_dir())
        {
            entries.push(Entry::new(name, &metadata, drive.read_only));
        }
    }
    Ok(entries)
}

fn query_directory(drive: &Drive, handle: &mut Handle, req: &Request) -> Result<Value, Status> {
    if !matches!(req.information_class, 0 | 1 | 2 | 3 | 12) {
        return Err(NOT_SUPPORTED);
    }
    if req.initial_query {
        handle.cursor = None;
        let entries = directory_contents(drive, handle, req.path.as_deref().unwrap_or_default())?;
        if entries.is_empty() {
            return Err(NO_SUCH_FILE);
        }
        handle.cursor = Some(entries.into_iter());
    }
    let entry = handle
        .cursor
        .as_mut()
        .and_then(Iterator::next)
        .ok_or(NO_MORE_FILES)?;
    Ok(json!({ "entry": entry }))
}

fn query_information(drive: &Drive, handle: &Handle, class: u32) -> Result<Value, Status> {
    let info = handle.metadata(drive)?;
    let name = handle
        .path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let attributes = attributes(&info, name, drive.read_only);
    match class {
        BASIC => Ok(json!({ "basic": {
            "creationTime": file_time(info.created().or_else(|_| info.modified())),
            "lastAccessTime": file_time(info.accessed()),
            "lastWriteTime": file_time(info.modified()),
            "changeTime": files::change_time(&info),
            "fileAttributes": attributes,
        } })),
        STANDARD_INFO => Ok(json!({ "standard": {
            "allocationSize": allocation(&info), "endOfFile": if info.is_dir() { 0 } else { info.len() },
            "numberOfLinks": files::links(&info), "deletePending": handle.delete_on_close, "directory": info.is_dir(),
        } })),
        ATTRIBUTE_TAG => {
            Ok(json!({ "attributeTag": { "fileAttributes": attributes, "reparseTag": 0 } }))
        }
        _ => Err(NOT_SUPPORTED),
    }
}

fn rename(drive: &Drive, handle: &Handle, req: &Request) -> Result<PathBuf, Status> {
    if !handle.may_delete || handle.path.as_os_str().is_empty() {
        return Err(ACCESS_DENIED);
    }
    let raw = req
        .rename_target
        .as_deref()
        .filter(|target| !target.trim().is_empty())
        .ok_or(NAME_INVALID)?;
    let path = relative_path(raw)?;
    if path.as_os_str().is_empty() {
        return Err(NAME_INVALID);
    }
    let target = drive.target(&path)?;
    if let Some(info) = &target.metadata
        && handle.path != path
    {
        if !req.replace_if_exists {
            return Err(COLLISION);
        }
        if info.is_dir() {
            return Err(ACCESS_DENIED);
        }
    }
    let from = drive.target(&handle.path)?;
    drive
        .root
        .rename(&from.entry, &drive.root, &target.entry)
        .map_err(map_error)?;
    Ok(path)
}

fn set_information(drive: &Drive, handle: &mut Handle, req: &Request) -> Result<Value, Status> {
    match req.information_class {
        DISPOSITION => {
            if !handle.may_delete || handle.path.as_os_str().is_empty() {
                return Err(ACCESS_DENIED);
            }
            let delete = req.delete_on_close.or(req.delete_pending).unwrap_or(false);
            if delete && handle.file.is_none() {
                let target = drive.target(&handle.path)?;
                if drive
                    .root
                    .read_dir(&target.contents)
                    .map_err(map_error)?
                    .next()
                    .is_some()
                {
                    return Err(DIRECTORY_NOT_EMPTY);
                }
            }
            handle.delete_on_close = delete;
        }
        END_OF_FILE => {
            let file = handle.file.as_ref().ok_or(IS_DIRECTORY)?;
            if handle.read_only {
                return Err(ACCESS_DENIED);
            }
            file.set_len(req.eof_size.ok_or(INVALID_PARAMETER)?)
                .map_err(map_error)?;
        }
        ALLOCATION => {}
        BASIC => {
            let atime = parse_time(req.last_access_time.as_ref());
            let mtime = parse_time(req.last_write_time.as_ref());
            if atime.is_some() || mtime.is_some() {
                if let Some(file) = handle.file.as_ref() {
                    files::set_file_times(file, atime, mtime)?;
                } else {
                    let target = drive.target(&handle.path)?;
                    drive
                        .root
                        .set_times(
                            target.contents,
                            atime.map(|time| {
                                SystemTimeSpec::Absolute(cap_std::time::SystemTime::from_std(time))
                            }),
                            mtime.map(|time| {
                                SystemTimeSpec::Absolute(cap_std::time::SystemTime::from_std(time))
                            }),
                        )
                        .map_err(map_error)?;
                }
            }
        }
        _ => return Err(NOT_SUPPORTED),
    }
    Ok(json!({}))
}

#[derive(Default)]
struct SessionEntry {
    retired: AtomicBool,
    inner: Mutex<Session>,
}

type SessionKey = (String, String);

#[derive(Default)]
pub struct RedirectedDrives(Mutex<HashMap<SessionKey, Arc<SessionEntry>>>);

impl RedirectedDrives {
    pub fn close_window(&self, owner: &str) {
        self.0.lock().unwrap().retain(|(window, _), entry| {
            if owner == window {
                entry.retired.store(true, Ordering::Release);
                false
            } else {
                true
            }
        });
    }
}

fn registration_error(error: &str) -> Value {
    json!({ "ok": false, "error": error, "registered": [], "rejected": [] })
}

#[tauri::command]
pub async fn rdpdr_pick_folder(window: WebviewWindow) -> Value {
    let options = DialogOptions::directory("Select Local Folder to Share");
    match dialogs::select_path(window, options).await {
        Ok(Some(path)) => json!({
            "ok": true, "canceled": false, "name": sanitize_name(None, &path), "path": path,
        }),
        Ok(None) => json!({"ok": true, "canceled": true}),
        Err(error) => json!({"ok": false, "error": error}),
    }
}

#[tauri::command]
pub async fn rdpdr_register_drives(
    window: WebviewWindow,
    session_id: String,
    drives: Vec<DriveConfig>,
) -> Value {
    if session_id.is_empty() {
        return registration_error("sessionId is required");
    }
    if let Err(error) = window.state::<AppLock>().require_unlocked() {
        return registration_error(&error);
    }
    let state = window.state::<RedirectedDrives>();
    let entry = state
        .0
        .lock()
        .unwrap()
        .entry((window.label().into(), session_id))
        .or_default()
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        let mut session = entry.inner.lock().unwrap();
        if entry.retired.load(Ordering::Acquire) {
            return registration_error("RDP drive session closed");
        }
        session.register(drives)
    })
    .await
    .unwrap_or_else(|error| registration_error(&error.to_string()))
}

fn with_response(req: &Request, result: Result<Value, Status>) -> Value {
    let (mut response, status) = match result {
        Ok(response) => (response, 0),
        Err(status) => (json!({}), status),
    };
    response["op"] = json!(req.op);
    response["deviceId"] = json!(req.device_id);
    response["completionId"] = json!(req.completion_id);
    response["status"] = json!(status);
    if req.op.starts_with("query_") {
        let class = if req.op == "query_directory" && req.information_class == 0 {
            3
        } else {
            req.information_class
        };
        response["informationClass"] = json!(class);
    }
    response
}

#[tauri::command]
pub async fn rdpdr_op(window: WebviewWindow, session_id: String, request: Value) -> Value {
    let fallback = Request {
        op: request["op"].as_str().unwrap_or_default().into(),
        device_id: request["deviceId"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .unwrap_or_default(),
        completion_id: request["completionId"]
            .as_u64()
            .and_then(|id| u32::try_from(id).ok())
            .unwrap_or_default(),
        ..Default::default()
    };
    let Ok(req) = serde_json::from_value::<Request>(request) else {
        return with_response(&fallback, Err(INVALID_PARAMETER));
    };
    if session_id.is_empty() {
        return with_response(&req, Err(INVALID_PARAMETER));
    }
    let state = window.state::<RedirectedDrives>();
    let entry = state
        .0
        .lock()
        .unwrap()
        .get(&(window.label().into(), session_id))
        .cloned();
    let Some(entry) = entry else {
        return with_response(
            &req,
            if req.op == "reset" {
                Ok(json!({}))
            } else {
                Err(NO_SUCH_FILE)
            },
        );
    };
    tauri::async_runtime::spawn_blocking(move || {
        let mut session = entry.inner.lock().unwrap();
        let result = if entry.retired.load(Ordering::Acquire) {
            Err(NO_SUCH_FILE)
        } else if !matches!(req.op.as_str(), "close" | "reset")
            && window.state::<AppLock>().require_unlocked().is_err()
        {
            Err(ACCESS_DENIED)
        } else {
            session.operation(&req)
        };
        with_response(&req, result)
    })
    .await
    .unwrap_or_else(|_| with_response(&fallback, Err(UNSUCCESSFUL)))
}

#[tauri::command]
pub fn rdpdr_cleanup(window: WebviewWindow, session_id: String) -> Value {
    if session_id.is_empty() {
        return json!({ "ok": false });
    }
    if let Some(entry) = window
        .state::<RedirectedDrives>()
        .0
        .lock()
        .unwrap()
        .remove(&(window.label().into(), session_id))
    {
        entry.retired.store(true, Ordering::Release);
    }
    json!({ "ok": true })
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture {
        directory: tempfile::TempDir,
        session: Session,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let mut session = Session::default();
            let result = session.register(vec![DriveConfig {
                device_id: Some(1),
                name: Some("Shared".into()),
                path: Some(directory.path().to_string_lossy().into_owned()),
                read_only: false,
            }]);
            assert_eq!(result["registered"].as_array().unwrap().len(), 1);
            Self { directory, session }
        }

        fn execute(&mut self, op: &str, fields: Value) -> Value {
            let mut request = fields;
            request["op"] = json!(op);
            if request["deviceId"].is_null() {
                request["deviceId"] = json!(1);
            }
            request["completionId"] = json!(23);
            let request: Request = serde_json::from_value(request).unwrap();
            let result = self.session.operation(&request);
            let response = with_response(&request, result);
            assert_eq!(response["completionId"], 23);
            response
        }

        fn success(&mut self, op: &str, fields: Value) -> Value {
            let response = self.execute(op, fields);
            assert_eq!(response["status"], 0, "{op}: {response}");
            response
        }

        fn open(&mut self, path: &str, mask: u32, disposition: u32, options: u32) -> Value {
            self.success("create", json!({
                "path": path, "desiredAccess": mask, "createDisposition": disposition, "createOptions": options,
            }))["fileId"].clone()
        }
    }

    #[test]
    fn redirected_drive_renames_folders_and_reads_file_ranges() {
        let mut fixture = Fixture::new();
        let dir = fixture.open("目录", DELETE, CREATE, DIRECTORY_FILE);
        let file = fixture.open(
            "目录\\数据.bin",
            GENERIC_WRITE | DELETE,
            CREATE,
            NON_DIRECTORY_FILE,
        );
        fixture.success("write", json!({"fileId": file, "data": [1, 77, 254, 13]}));
        fixture.success(
            "write",
            json!({"fileId": file, "offset": 2, "data": "AP8="}),
        );
        let response = fixture.success("read", json!({"fileId": file, "offset": 1, "length": 50}));
        assert_eq!(
            STANDARD.decode(response["data"].as_str().unwrap()).unwrap(),
            [77, 0, 255]
        );
        let rename = json!({"fileId": dir, "informationClass": RENAME, "renameTarget": "moved"});
        let result = fixture.execute("set_information", rename.clone());
        let file = if cfg!(windows) && result["status"] == ACCESS_DENIED {
            // NTFS can refuse folder renames while a file in that folder is open.
            fixture.success("close", json!({"fileId": file}));
            fixture.success("set_information", rename);
            fixture.open(
                "moved/数据.bin",
                GENERIC_WRITE | DELETE,
                OPEN,
                NON_DIRECTORY_FILE,
            )
        } else {
            assert_eq!(result["status"], 0, "{result}");
            file
        };
        assert!(fixture.directory.path().join("moved/数据.bin").is_file());
        let info = fixture.success(
            "query_information",
            json!({"fileId": file, "informationClass": STANDARD_INFO}),
        );
        assert_eq!(info["standard"]["endOfFile"], 4);
        fixture.success(
            "set_information",
            json!({"fileId": file, "informationClass": END_OF_FILE, "eofSize": 2}),
        );
        fixture.success(
            "set_information",
            json!({"fileId": file, "informationClass": DISPOSITION, "deletePending": true}),
        );
        fixture.success("close", json!({"fileId": file}));
        assert!(!fixture.directory.path().join("moved/数据.bin").exists());
    }

    #[test]
    fn redirected_drive_enforces_read_only_state_device_scope_and_reset() {
        let mut fixture = Fixture::new();
        let path = fixture.directory.path();
        std::fs::write(path.join("Example"), b"existing").unwrap();
        std::fs::write(path.join("Example.txt"), b"other").unwrap();
        let dir = fixture.open("\\", MAXIMUM_ALLOWED, OPEN, DIRECTORY_FILE);
        let file = fixture.open("Example", GENERIC_WRITE, OPEN, NON_DIRECTORY_FILE);
        let lookup = fixture.execute("create", json!({
            "path": "missing", "createDisposition": OPEN, "desiredAccess": READ_ATTRIBUTES | SYNCHRONIZE,
        }));
        assert_eq!(lookup["status"], NO_SUCH_FILE);
        for (device, name) in [(1, "Shared"), (2, "Second")] {
            fixture.session.drives.insert(
                device,
                Drive::open(fixture.directory.path(), Some(name), true).unwrap(),
            );
        }
        let out = fixture.execute("write", json!({"fileId": file, "data": [0]}));
        assert_eq!(out["status"], MEDIA_WRITE_PROTECTED);
        let out = fixture.execute("read", json!({"deviceId": 2, "fileId": file, "length": 1}));
        assert_eq!(out["status"], NO_SUCH_FILE);
        let out = fixture.execute(
            "create",
            json!({"path": "new", "createDisposition": CREATE}),
        );
        assert_eq!(out["status"], MEDIA_WRITE_PROTECTED);
        let out = fixture.success(
            "query_directory",
            json!({"fileId": dir, "path": "\\example.*", "initialQuery": true}),
        );
        assert_eq!(out["entry"]["fileName"], "Example");
        let out = fixture.success("query_directory", json!({"fileId": dir}));
        assert_eq!(out["entry"]["fileName"], "Example.txt");
        let out = fixture.execute("query_directory", json!({"fileId": dir}));
        assert_eq!(out["status"], NO_MORE_FILES);
        let out = fixture.success(
            "query_volume_information",
            json!({"fileId": dir, "informationClass": 5}),
        );
        assert_eq!(out["attribute"]["attributes"], 0x0008_0007);
        fixture.success("reset", json!({}));
        let out = fixture.execute("read", json!({"fileId": file, "length": 1}));
        assert_eq!(out["status"], NO_SUCH_FILE);
    }

    #[cfg(unix)]
    #[test]
    fn redirected_drive_resolves_in_tree_links_and_refuses_links_outside_the_shared_root() {
        use std::os::unix::fs::symlink;
        let mut fixture = Fixture::new();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("proof.txt"), b"unshared").unwrap();
        let root = fixture.directory.path().canonicalize().unwrap();
        std::fs::create_dir(root.join("folder")).unwrap();
        std::fs::write(root.join("folder/file.txt"), b"shared").unwrap();
        symlink(root.join("folder"), root.join("inside")).unwrap();
        symlink(outside.path(), root.join("outside")).unwrap();
        let inner = fixture.open("inside/file.txt", 0, OPEN, NON_DIRECTORY_FILE);
        assert_eq!(
            fixture.success("read", json!({"fileId": inner, "length": 10}))["data"],
            "c2hhcmVk"
        );
        for path in [
            "outside/proof.txt",
            "outside/new",
            "../unshared",
            "folder:file.txt",
        ] {
            let response = fixture.execute(
                "create",
                json!({"path": path, "createDisposition": OPEN_IF}),
            );
            assert_eq!(response["status"], ACCESS_DENIED, "{path}: {response}");
        }
        assert_eq!(
            std::fs::read(outside.path().join("proof.txt")).unwrap(),
            b"unshared"
        );
        assert!(!outside.path().join("new").exists());
    }
}
