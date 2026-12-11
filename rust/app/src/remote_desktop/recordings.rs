mod media;
mod store;
mod webm;

use std::{
    fs::File,
    io,
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use uuid::Uuid;

use crate::{
    app_lock::AppLock,
    dialogs::{self, Filter, Options as DialogOptions},
};

use self::{
    media::Media,
    store::{FileKind, Retention, Store, valid_id},
};

pub struct Recordings {
    store: Arc<Mutex<Store>>,
    media: Media,
    server: tauri::async_runtime::JoinHandle<io::Result<()>>,
}

type Result<T> = std::result::Result<T, String>;

impl Recordings {
    pub fn start(app: AppHandle, path: PathBuf) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let media = Media {
            address: listener.local_addr()?,
            token: format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple()),
        };
        let store = Arc::new(Mutex::new(Store::new(path)));
        let _ = store.lock().unwrap().cleanup(&Retention::default());
        let control = crate::loopback_control::register(media.address.port());
        let server_media = media.clone();
        let server_store = store.clone();
        let server = tauri::async_runtime::spawn(async move {
            let _control = control;
            media::serve(listener, server_media, server_store, app).await
        });
        Ok(Self {
            store,
            media,
            server,
        })
    }

    pub fn close_window(&self, label: &str) {
        let store = self.store.clone();
        let label = label.to_owned();
        tauri::async_runtime::spawn_blocking(move || store.lock().unwrap().close_window(&label));
    }

    pub fn shutdown(&self) {
        self.server.abort();
    }

    pub fn origin(&self) -> String {
        format!("http://{}", self.media.address)
    }
}

pub fn allow_media_source(html: &[u8], origin: &str) -> Option<Vec<u8>> {
    let html = std::str::from_utf8(html).ok()?;
    let attribute = "http-equiv=\"Content-Security-Policy\"";
    let (prefix, meta) = html.split_once(attribute)?;
    let (before, content) = meta.split_once("content=\"")?;
    let (csp, tail) = content.split_once('"')?;
    let mut updated = String::from(prefix);
    updated.push_str(attribute);
    updated.push_str(before);
    updated.push_str("content=\"");
    for directive in csp.split_terminator(';') {
        updated.push_str(directive);
        let name = directive.split_whitespace().next();
        if matches!(name, Some("connect-src" | "img-src" | "media-src")) {
            updated.push(' ');
            updated.push_str(origin);
        }
        updated.push(';');
    }
    updated.push('"');
    updated.push_str(tail);
    Some(updated.into_bytes())
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub enum Operation {
    Begin,
    Append {
        recording_id: String,
        chunk: String,
    },
    Finish {
        recording_id: String,
        duration_ms: Option<f64>,
        #[serde(flatten)]
        retention: Retention,
    },
    Abort {
        recording_id: String,
    },
    GetPlaybackUrl {
        recording_id: String,
    },
    SaveThumbnail {
        id: Option<String>,
        data: String,
    },
    GetThumbnailUrl {
        id: String,
    },
    Delete {
        recording_id: String,
    },
    DeleteMany {
        #[serde(default)]
        recording_ids: Vec<String>,
    },
    ClearAll {
        #[serde(default)]
        protected_ids: Vec<String>,
    },
    GetStats,
    OpenFolder,
    RunGc {
        #[serde(flatten)]
        retention: Retention,
    },
}

fn read_url(store: &Store, media: &Media, kind: FileKind, id: &str) -> Value {
    let Some(metadata) = store
        .open(id, kind)
        .ok()
        .and_then(|file| file.metadata().ok())
    else {
        return json!({ "url": null, "exists": false });
    };
    json!({ "url": media.url(kind, id), "exists": true, "bytes": metadata.len() })
}

fn decode(data: &str, limit: usize) -> Result<Vec<u8>> {
    if data.len() > limit.div_ceil(3) * 4 {
        return Err("Recording payload is too large".into());
    }
    let bytes = STANDARD
        .decode(data)
        .map_err(|_| "Invalid recording data")?;
    if bytes.len() > limit {
        return Err("Recording payload is too large".into());
    }
    Ok(bytes)
}

fn execute(store: &Mutex<Store>, media: &Media, owner: String, op: Operation) -> Result<Value> {
    fn io_error(error: io::Error) -> String {
        error.to_string()
    }
    if let Operation::Finish {
        recording_id,
        duration_ms,
        mut retention,
    } = op
    {
        let duration = duration_ms
            .filter(|value| value.is_finite() && *value > 0.0)
            .unwrap_or_default()
            .round();
        let finalization = store.lock().unwrap().start_finish(&owner, &recording_id)?;
        let published = finalization.publish(duration);
        let mut store = store.lock().unwrap();
        store.end_finish(&recording_id, published.is_ok());
        let (bytes, transcoded) = published.map_err(io_error)?;
        if retention.max_bytes.is_some_and(|value| value > 0)
            || retention.retention_days.is_some_and(|value| value > 0.0)
        {
            retention.protected_ids.push(recording_id.clone());
            let _ = store.cleanup(&retention);
        }
        let mut result = json!({
            "recordingId": recording_id, "bytes": bytes, "durationMs": duration,
            "playbackUrl": media.url(FileKind::Video, &recording_id)
        });
        if transcoded {
            result["mimeType"] = json!("video/webm");
        }
        return Ok(result);
    }
    let mut store = store.lock().unwrap();
    match op {
        Operation::Begin => Ok(json!({ "recordingId": store.begin(owner).map_err(io_error)? })),
        Operation::Append {
            recording_id,
            chunk,
        } => {
            let bytes = decode(&chunk, 32 * 1024 * 1024)?;
            Ok(json!({ "bytesWritten": store.append(&owner, &recording_id, &bytes)? }))
        }
        Operation::Finish { .. } => unreachable!("finish handled before locking the store"),
        Operation::Abort { recording_id } => {
            Ok(json!({ "ok": store.abort(&owner, &recording_id).map_err(io_error)? }))
        }
        Operation::GetPlaybackUrl { recording_id } => {
            Ok(read_url(&store, media, FileKind::Video, &recording_id))
        }
        Operation::SaveThumbnail { id, data } => {
            let id = id
                .filter(|value| !value.is_empty())
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let bytes = decode(&data, store::MAX_THUMBNAIL_BYTES)?;
            store.thumbnail(&id, &bytes).map_err(io_error)?;
            Ok(
                json!({ "ok": true, "id": id, "url": media.url(FileKind::Thumbnail, &id), "bytes": bytes.len() }),
            )
        }
        Operation::GetThumbnailUrl { id } => Ok(read_url(&store, media, FileKind::Thumbnail, &id)),
        Operation::Delete { recording_id } => {
            Ok(json!({ "ok": store.delete(&recording_id).map_err(io_error)? }))
        }
        Operation::DeleteMany { recording_ids } => {
            let deleted = recording_ids
                .iter()
                .filter(|id| store.delete(id).unwrap_or(false))
                .count();
            Ok(json!({ "deleted": deleted }))
        }
        Operation::ClearAll { protected_ids } => {
            Ok(json!({ "deleted": store.clear(&protected_ids).map_err(io_error)? }))
        }
        Operation::GetStats => store.stats().map_err(io_error),
        Operation::OpenFolder => {
            store.ensure_directory().map_err(io_error)?;
            Ok(json!({ "ok": open::that_detached(&store.path).is_ok() }))
        }
        Operation::RunGc { retention } => {
            Ok(json!({ "deleted": store.cleanup(&retention).map_err(io_error)? }))
        }
    }
}

#[tauri::command]
pub async fn recordings_operation(window: WebviewWindow, options: Operation) -> Result<Value> {
    let state = window.state::<Recordings>();
    let (store, media) = (state.store.clone(), state.media.clone());
    let owner = window.label().to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        execute(&store, &media, owner, options)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn export_name(name: Option<&str>, id: &str) -> PathBuf {
    let name = name
        .and_then(|name| name.trim().rsplit(['/', '\\']).next())
        .unwrap_or_default();
    let mut sanitized: String = name
        .chars()
        .map(|character| {
            if character < ' '
                || ['<', '>', ':', '"', '/', '\\', '|', '?', '*'].contains(&character)
            {
                '_'
            } else {
                character
            }
        })
        .collect();
    sanitized = sanitized.trim_start_matches('.').to_owned();
    if sanitized.is_empty() {
        sanitized = format!("recording-{id}");
    }
    if !sanitized.to_ascii_lowercase().ends_with(".webm") {
        sanitized.push_str(".webm");
    }
    PathBuf::from(sanitized)
}

#[tauri::command]
pub async fn recording_export(
    window: WebviewWindow,
    recording_id: String,
    default_file_name: Option<String>,
) -> Result<Value> {
    if !valid_id(&recording_id) {
        return Err("Invalid recordingId".into());
    }
    window.state::<AppLock>().require_unlocked()?;
    let store = window.state::<Recordings>().store.clone();
    let name = export_name(default_file_name.as_deref(), &recording_id);
    let source = tauri::async_runtime::spawn_blocking(move || -> Result<File> {
        store
            .lock()
            .unwrap()
            .open(&recording_id, FileKind::Video)
            .map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())??;
    let dialog = DialogOptions::save_file(name, vec![Filter::new("WebM Video", &["webm"])])
        .with_title("Export Session Recording");
    let Some(target) = dialogs::select_path(window.clone(), dialog).await? else {
        return Ok(json!({ "saved": false }));
    };
    window.state::<AppLock>().require_unlocked()?;
    tauri::async_runtime::spawn_blocking(move || {
        store::export(source, Path::new(&target)).map_err(|error| error.to_string())?;
        Ok(json!({ "saved": true, "filePath": target }))
    })
    .await
    .map_err(|error| error.to_string())?
}
