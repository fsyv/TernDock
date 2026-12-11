use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;

use super::{
    SftpSessions,
    transfers::{Transfer, cancel_transfer, start_transfer},
};
use crate::{
    app_lock::AppLock,
    temp_dirs::{self, TempDirs},
};

const MAX_WATCHES: usize = 256;
const SYNCED: &str = "netcatty:filewatch:synced";
const ERROR: &str = "netcatty:filewatch:error";
const STOPPED: &str = "netcatty:filewatch:stopped";

#[derive(Default)]
pub(crate) struct ExternalEdits(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    downloads: HashMap<PathBuf, Arc<Edit>>,
    watches: HashMap<String, Arc<Watch>>,
}

struct Edit {
    _workspace: tempfile::TempDir,
    owner: String,
    sftp_id: String,
    path: PathBuf,
    original: FileVersion,
}

struct Watch {
    id: String,
    edit: Arc<Edit>,
    remote_path: String,
    encoding: Mutex<Option<String>>,
    cancel: CancellationToken,
}

impl Watch {
    fn details(&self) -> Value {
        json!({ "watchId": self.id, "localPath": self.edit.path, "remotePath": self.remote_path, "sftpId": self.edit.sftp_id })
    }
}

impl ExternalEdits {
    pub(crate) fn release(&self, owner: &str, session: Option<&str>) -> Vec<Value> {
        let mut registry = self.0.lock().unwrap();
        let owned =
            |edit: &Edit| edit.owner == owner && session.is_none_or(|id| edit.sftp_id == id);
        let mut stopped = Vec::new();
        registry.watches.retain(|_, watch| {
            if !owned(&watch.edit) {
                return true;
            }
            watch.cancel.cancel();
            stopped.push(watch.details());
            false
        });
        registry.downloads.retain(|_, edit| !owned(edit));
        stopped
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Download {
    sftp_id: String,
    remote_path: String,
    file_name: String,
    encoding: Option<String>,
    transfer_id: Option<String>,
}

#[tauri::command]
pub(crate) async fn download_sftp_edit(
    window: WebviewWindow,
    options: Download,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    window
        .state::<SftpSessions>()
        .get(window.label(), &options.sftp_id)?;
    let workspace = window
        .state::<TempDirs>()
        .workspace("edit")
        .map_err(|error| error.to_string())?;
    let path = workspace.path().join(file_name(&options.file_name));
    let id = options
        .transfer_id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| format!("download-temp-{}", uuid::Uuid::new_v4()));
    let transfer = Transfer::download_for_editor(
        id.clone(),
        options.sftp_id.clone(),
        options.remote_path,
        path.to_string_lossy().into_owned(),
        options.encoding,
    );
    let result = start_transfer(window.clone(), transfer).await?;
    if result["cancelled"] == true {
        return Ok(json!({ "cancelled": true, "localPath": "", "transferId": id }));
    }
    if let Some(error) = result["error"].as_str() {
        return Err(error.to_owned());
    }
    let version = file_version(&path)
        .await
        .map_err(|error| error.to_string())?;
    window.state::<AppLock>().require_unlocked()?;
    let edits = window.state::<ExternalEdits>();
    let mut registry = edits.0.lock().unwrap();
    window
        .state::<SftpSessions>()
        .get(window.label(), &options.sftp_id)?;
    registry.downloads.insert(
        path.clone(),
        Arc::new(Edit {
            _workspace: workspace,
            owner: window.label().to_owned(),
            sftp_id: options.sftp_id,
            path: path.clone(),
            original: version,
        }),
    );
    Ok(json!({ "cancelled": false, "localPath": path, "transferId": id }))
}

fn file_name(name: &str) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_control() || "<>:\"/\\|?*".contains(c) {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Keep the editor's filename extension while avoiding Windows device names.
    format!("edit-{}", safe.trim_matches(['.', ' ']))
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Request {
    Start {
        local_path: PathBuf,
        remote_path: String,
        sftp_id: String,
        encoding: Option<String>,
    },
    Stop {
        watch_id: String,
        cleanup_temp_file: bool,
    },
    List,
    Register {
        sftp_id: String,
        local_path: PathBuf,
    },
    Unregister {
        sftp_id: String,
        local_path: PathBuf,
    },
    Delete {
        local_path: PathBuf,
    },
}

#[tauri::command]
pub(crate) async fn sftp_editor_watch(
    window: WebviewWindow,
    request: Request,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let state = window.state::<ExternalEdits>();
    let mut registry = state.0.lock().unwrap();
    let owner = window.label();
    match request {
        Request::Start {
            local_path,
            remote_path,
            sftp_id,
            encoding,
        } => {
            let edit = registry
                .downloads
                .get(&local_path)
                .filter(|edit| edit.owner == owner && edit.sftp_id == sftp_id)
                .cloned()
                .ok_or("The file does not belong to this SFTP editing session")?;
            window.state::<SftpSessions>().get(owner, &sftp_id)?;
            if let Some(watch) = registry
                .watches
                .values()
                .find(|watch| Arc::ptr_eq(&edit, &watch.edit) && watch.remote_path == remote_path)
            {
                *watch.encoding.lock().unwrap() = encoding;
                return Ok(json!({ "watchId": watch.id, "reused": true }));
            }
            if registry.watches.len() >= MAX_WATCHES {
                return Err(format!(
                    "Too many active external file watches (max {MAX_WATCHES})"
                ));
            }
            let id = format!("watch-{}", uuid::Uuid::new_v4());
            let watch = Arc::new(Watch {
                id: id.clone(),
                edit,
                remote_path,
                encoding: Mutex::new(encoding),
                cancel: CancellationToken::new(),
            });
            registry.watches.insert(id.clone(), watch.clone());
            tauri::async_runtime::spawn(poll(window.clone(), watch));
            Ok(json!({ "watchId": id }))
        }
        Request::Stop {
            watch_id,
            cleanup_temp_file,
        } => {
            let Some(watch) = registry
                .watches
                .get(&watch_id)
                .filter(|watch| watch.edit.owner == owner)
                .cloned()
            else {
                return Ok(json!({ "success": false }));
            };
            registry.watches.remove(&watch_id);
            watch.cancel.cancel();
            if cleanup_temp_file
                && !registry
                    .watches
                    .values()
                    .any(|peer| Arc::ptr_eq(&watch.edit, &peer.edit))
            {
                registry.downloads.remove(&watch.edit.path);
            }
            Ok(json!({ "success": true }))
        }
        Request::List => Ok(Value::Array(
            registry
                .watches
                .values()
                .filter(|watch| watch.edit.owner == owner)
                .map(|watch| watch.details())
                .collect(),
        )),
        Request::Register {
            sftp_id,
            local_path,
        } => {
            let owned = registry
                .downloads
                .get(&local_path)
                .is_some_and(|edit| edit.owner == owner && edit.sftp_id == sftp_id);
            Ok(json!({ "success": owned }))
        }
        Request::Unregister {
            sftp_id,
            local_path,
        } => {
            let tracked = registry
                .downloads
                .get(&local_path)
                .is_some_and(|edit| edit.owner == owner && edit.sftp_id == sftp_id);
            if tracked {
                remove_edit(&mut registry, &local_path);
            }
            Ok(json!({ "success": tracked, "retained": false, "wasTracked": tracked }))
        }
        Request::Delete { local_path } => {
            let owned = registry
                .downloads
                .get(&local_path)
                .is_some_and(|edit| edit.owner == owner);
            if owned {
                remove_edit(&mut registry, &local_path);
            }
            Ok(json!({ "success": owned }))
        }
    }
}

fn remove_edit(registry: &mut Registry, path: &Path) {
    registry.watches.retain(|_, watch| {
        if watch.edit.path != path {
            return true;
        }
        watch.cancel.cancel();
        false
    });
    registry.downloads.remove(path);
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileVersion {
    modified: SystemTime,
    bytes: u64,
}

async fn file_version(path: &Path) -> io::Result<FileVersion> {
    let metadata = tokio::fs::symlink_metadata(path).await?;
    if !metadata.is_file() || temp_dirs::linked(&metadata) {
        return Err(io::Error::other(
            "The editor copy is no longer a regular file",
        ));
    }
    Ok(FileVersion {
        modified: metadata.modified()?,
        bytes: metadata.len(),
    })
}

async fn poll(window: WebviewWindow, watch: Arc<Watch>) {
    let mut saved = watch.edit.original;
    let mut sequence = 0;
    loop {
        tokio::select! {
            biased;
            _ = watch.cancel.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_secs(1)) => {},
        }
        if window.state::<AppLock>().require_unlocked().is_err() {
            continue;
        }
        match file_version(&watch.edit.path).await {
            Ok(observed) if observed == saved => continue,
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                remove_edit(
                    &mut window.state::<ExternalEdits>().0.lock().unwrap(),
                    &watch.edit.path,
                );
                let _ = window.emit(STOPPED, watch.details());
                return;
            }
            Err(error) => {
                let mut details = watch.details();
                details["error"] = json!(error.to_string());
                let _ = window.emit(ERROR, details);
                continue;
            }
        }
        tokio::select! {
            biased;
            _ = watch.cancel.cancelled() => return,
            _ = tokio::time::sleep(Duration::from_millis(500)) => {},
        }
        let Ok(version) = file_version(&watch.edit.path).await else {
            continue;
        };
        if saved == version || window.state::<AppLock>().require_unlocked().is_err() {
            continue;
        }
        saved = version;
        sequence += 1;
        let id = format!("filewatch-{}-{sequence}", watch.id);
        let encoding = watch.encoding.lock().unwrap().clone();
        let transfer = Transfer::upload_from_editor(
            id.clone(),
            watch.edit.sftp_id.clone(),
            watch.edit.path.to_string_lossy().into_owned(),
            watch.remote_path.clone(),
            encoding,
            version.bytes,
        );
        let upload = start_transfer(window.clone(), transfer);
        tokio::pin!(upload);
        let result = tokio::select! {
            biased;
            result = &mut upload => result,
            _ = watch.cancel.cancelled() => {
                cancel_transfer(window.clone(), &id);
                let _ = upload.await;
                return;
            }
        };
        if watch.cancel.is_cancelled() {
            return;
        }
        let mut details = watch.details();
        match result.and_then(|result| {
            if let Some(error) = result["error"].as_str() {
                return Err(error.to_owned());
            }
            Ok(result)
        }) {
            Ok(result) => {
                details["bytesWritten"] = result["totalBytes"].clone();
                let _ = window.emit(SYNCED, details);
            }
            Err(error) => {
                details["error"] = json!(error);
                let _ = window.emit(ERROR, details);
            }
        }
    }
}
