use std::{
    collections::HashMap,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::Mutex,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

use crate::{app_lock::AppLock, temp_dirs::TempDirs};

const MAX_CHUNK: usize = 512 * 1024;

#[derive(Default)]
pub(crate) struct UploadStages(Mutex<Stages>);

#[derive(Default)]
struct Stages {
    pending: HashMap<Uuid, Stage>,
    completed: HashMap<PathBuf, String>,
}

struct Stage {
    file: File,
    path: PathBuf,
    workspace: tempfile::TempDir,
    owner: String,
    written: u64,
    size: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Request {
    Open { name: String, size: u64 },
    Write { id: Uuid, data: String },
    Finish { id: Uuid },
    Abort { id: Uuid },
    Delete { path: PathBuf },
}

impl UploadStages {
    pub(crate) fn close_window(&self, owner: &str) {
        let mut state = self.0.lock().unwrap();
        state.pending.retain(|_, stage| stage.owner != owner);
        state.completed.retain(|_, window| window != owner);
    }
}

#[tauri::command]
pub(crate) async fn upload_stage(window: WebviewWindow, request: Request) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        if !matches!(request, Request::Abort { .. }) {
            window.state::<AppLock>().require_unlocked()?;
        }
        let service = window.state::<UploadStages>();
        let owner = window.label();
        let mut state = service.0.lock().unwrap();
        match request {
            Request::Open { name, size } => {
                let id = Uuid::new_v4();
                let workspace = window
                    .state::<TempDirs>()
                    .workspace("upload")
                    .map_err(error)?;
                let path = workspace.path().join(safe_name(&name));
                let file = File::options()
                    .create_new(true)
                    .write(true)
                    .open(&path)
                    .map_err(error)?;
                state.pending.insert(
                    id,
                    Stage {
                        file,
                        path: path.clone(),
                        workspace,
                        owner: owner.into(),
                        written: 0,
                        size,
                    },
                );
                Ok(json!({"stageId":id,"localPath":path}))
            }
            Request::Write { id, data } => {
                let stage = state
                    .pending
                    .get_mut(&id)
                    .filter(|stage| stage.owner == owner)
                    .ok_or("Upload staging handle is closed or invalid")?;
                if data.len() > MAX_CHUNK.div_ceil(3) * 4 {
                    return Err("Upload staging chunk is too large".into());
                }
                let bytes = STANDARD.decode(data).map_err(error)?;
                if bytes.len() > MAX_CHUNK || bytes.len() as u64 > stage.size - stage.written {
                    return Err("Upload staging exceeded the declared file size".into());
                }
                stage.file.write_all(&bytes).map_err(error)?;
                stage.written += bytes.len() as u64;
                Ok(json!({"bytesWritten":bytes.len()}))
            }
            Request::Finish { id } => {
                let Stage {
                    file,
                    path,
                    workspace,
                    written,
                    size,
                    ..
                } = remove_owned(&mut state, owner, id)
                    .ok_or("Upload staging handle is closed or invalid")?;
                if size != written {
                    return Err("Unable to stage the complete upload file".into());
                }
                file.sync_all().map_err(error)?;
                drop(file);
                let _ = workspace.keep();
                state.completed.insert(path.clone(), owner.into());
                Ok(json!({"localPath":path}))
            }
            Request::Abort { id } => {
                Ok(json!({"success":remove_owned(&mut state, owner, id).is_some()}))
            }
            Request::Delete { path } => {
                let permitted = match state.completed.get(&path) {
                    Some(window) => window == owner,
                    None => window.state::<TempDirs>().contains_upload(&path),
                };
                if !permitted || state.pending.values().any(|stage| stage.path == path) {
                    return Ok(json!({"success":false}));
                }
                fs::remove_file(&path).map_err(error)?;
                state.completed.remove(&path);
                if let Some(parent) = path.parent() {
                    let _ = fs::remove_dir(parent);
                }
                Ok(json!({"success":true}))
            }
        }
    })
    .await
    .map_err(error)?
}

fn remove_owned(state: &mut Stages, owner: &str, id: Uuid) -> Option<Stage> {
    if state
        .pending
        .get(&id)
        .is_some_and(|stage| stage.owner == owner)
    {
        state.pending.remove(&id)
    } else {
        None
    }
}

fn safe_name(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let sanitized: String = name
        .chars()
        .map(|ch| {
            if ch.is_control() || "<>:\"|?*".contains(ch) {
                '_'
            } else {
                ch
            }
        })
        .take(100)
        .collect();
    let sanitized = sanitized.trim_matches(['.', ' ']);
    let is_reserved = Path::new(sanitized)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .is_some_and(|stem| {
            let stem = stem
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            matches!(
                stem.as_str(),
                "CON" | "AUX" | "PRN" | "NUL" | "CONIN$" | "CONOUT$"
            ) || stem
                .strip_prefix("COM")
                .or_else(|| stem.strip_prefix("LPT"))
                .is_some_and(|n| {
                    matches!(
                        n,
                        "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                })
        });
    if sanitized.is_empty() {
        "upload.bin".into()
    } else if is_reserved {
        format!("_{sanitized}")
    } else {
        sanitized.into()
    }
}

fn error(error: impl std::fmt::Display) -> String {
    error.to_string()
}
