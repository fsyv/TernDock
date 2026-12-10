use std::collections::{HashMap, HashSet};
use std::io;
use std::path::PathBuf;
use std::sync::Mutex;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::sync::watch;

use crate::{app_lock::AppLock, temp_dirs::TempDirs};

mod chunks;
mod storage;

use storage::{
    Disk, MAX_CHARS, QUOTA_ERROR, Record, STORAGE_ERROR, WRITE_LIMIT_ERROR, bounded, is_handle,
    now_ms,
};

const CHAT_CLEARED: &str = "Chat session was cleared while output was being saved.";
const TERMINAL_CLOSED: &str = "Terminal session is already closed.";
const TERMINAL_CLOSED_DURING: &str = "Terminal session closed while output was being saved.";

#[derive(Default)]
pub(crate) struct ToolOutputs(Mutex<Lifecycle>);

#[derive(Default)]
struct Lifecycle {
    chats: HashMap<String, Chat>,
    closed: HashSet<String>,
}

type DeletionReply = Result<Value, String>;

#[derive(Default)]
struct Chat {
    generation: u64,
    deleting: Option<watch::Sender<Option<DeletionReply>>>,
}

#[derive(Clone, Copy)]
struct Lease {
    generation: u64,
    deleting: bool,
}

impl Lifecycle {
    fn lease(&self, chat: &str) -> Lease {
        self.chats.get(chat).map_or(
            Lease {
                generation: 0,
                deleting: false,
            },
            |chat| Lease {
                generation: chat.generation,
                deleting: chat.deleting.is_some(),
            },
        )
    }

    fn validate(&self, record: &Record, lease: Lease, saving: bool) -> Result<(), &'static str> {
        let current = self.lease(&record.chat);
        if lease.deleting || current.deleting || current.generation != lease.generation {
            return Err(CHAT_CLEARED);
        }
        if record
            .terminal
            .as_ref()
            .is_some_and(|terminal| self.closed.contains(terminal))
        {
            return Err(if saving {
                TERMINAL_CLOSED_DURING
            } else {
                TERMINAL_CLOSED
            });
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Request {
    Status,
    Write {
        record: Value,
        content: String,
    },
    Restore {
        handle_id: String,
        chat_session_id: String,
    },
    Read {
        path: PathBuf,
        request: Option<Value>,
    },
    Delete {
        path: PathBuf,
    },
    DeleteChat {
        chat_session_id: String,
    },
    DeleteChatTerminal {
        chat_session_id: String,
        terminal_session_id: String,
    },
    DeleteTerminal {
        terminal_session_id: String,
    },
}

impl Request {
    fn if_unavailable(&self, error: &str) -> Value {
        match self {
            Self::Status => json!({ "durable": false, "reason": STORAGE_ERROR }),
            Self::Write { .. } => failed(error),
            Self::Restore { .. } | Self::Read { .. } => Value::Null,
            Self::Delete { .. } => json!({ "ok": false }),
            _ => deleted(0),
        }
    }
}

#[tauri::command]
pub(crate) async fn tool_output(window: WebviewWindow, request: Request) -> Result<Value, String> {
    let label = window.label();
    if !matches!(label, "main" | "settings")
        && !label.starts_with("session-window-")
        && !label.starts_with("terminal-popup-")
    {
        return Err("This window does not own conversation output".into());
    }
    let app = window.app_handle().clone();
    app.state::<AppLock>().require_unlocked()?;
    let life = app.state::<ToolOutputs>();
    let lease = match &request {
        Request::Write { record, content } => {
            let Some(record) = Record::parse(record) else {
                return Ok(failed(WRITE_LIMIT_ERROR));
            };
            if content.encode_utf16().count() != record.chars || record.chars > MAX_CHARS {
                return Ok(failed(WRITE_LIMIT_ERROR));
            }
            Some(life.0.lock().unwrap().lease(&record.chat))
        }
        Request::Restore {
            handle_id,
            chat_session_id,
        } => {
            if !is_handle(handle_id) || !bounded(chat_session_id, 512) {
                return Ok(Value::Null);
            }
            Some(life.0.lock().unwrap().lease(chat_session_id))
        }
        Request::DeleteChat { chat_session_id } => {
            if !bounded(chat_session_id, 512) {
                return Ok(deleted(0));
            }
            return delete_chat(app.clone(), chat_session_id).await;
        }
        Request::DeleteChatTerminal {
            chat_session_id,
            terminal_session_id,
        } => {
            if !bounded(chat_session_id, 512) || !bounded(terminal_session_id, 512) {
                return Ok(deleted(0));
            }
            life.0
                .lock()
                .unwrap()
                .closed
                .insert(terminal_session_id.clone());
            None
        }
        Request::DeleteTerminal {
            terminal_session_id,
        } => {
            if !bounded(terminal_session_id, 512) {
                return Ok(deleted(0));
            }
            life.0
                .lock()
                .unwrap()
                .closed
                .insert(terminal_session_id.clone());
            None
        }
        _ => None,
    };
    run(app.clone(), request, lease).await
}

async fn delete_chat(app: AppHandle, chat: &str) -> DeletionReply {
    let state = app.state::<ToolOutputs>();
    let mut subscriber = {
        let mut state = state.0.lock().unwrap();
        let current = state.chats.entry(chat.to_owned()).or_default();
        current.generation = current.generation.wrapping_add(1);
        if let Some(deletion) = &current.deleting {
            Some(deletion.subscribe())
        } else {
            let (sender, _) = watch::channel(None);
            current.deleting = Some(sender);
            None
        }
    };
    if let Some(subscriber) = &mut subscriber {
        // Share the deletion's count when two windows clear the same chat.
        subscriber
            .changed()
            .await
            .map_err(|error| error.to_string())?;
        return subscriber
            .borrow_and_update()
            .clone()
            .unwrap_or_else(|| Ok(deleted(0)));
    }
    let result = run(
        app.clone(),
        Request::DeleteChat {
            chat_session_id: chat.into(),
        },
        None,
    )
    .await;
    let mut state = state.0.lock().unwrap();
    if let Some(deletion) = state
        .chats
        .get_mut(chat)
        .and_then(|chat| chat.deleting.take())
    {
        deletion.send_replace(Some(result.clone()));
    }
    result
}

async fn run(app: AppHandle, request: Request, lease: Option<Lease>) -> DeletionReply {
    let worker = app.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let directories = worker.state::<TempDirs>();
        let state = worker.state::<ToolOutputs>();
        let lock = worker.state::<AppLock>();
        for _ in 0..2 {
            lock.require_unlocked()?;
            let attempt = directories.with_directory(|root| {
                let disk = Disk::open(root)?;
                let output = operate(&worker, &state, &disk, &request, lease);
                if disk.still_current() {
                    return Ok(Some(output));
                }
                if matches!(request, Request::Write { .. }) {
                    if let Some(name) = output["path"]
                        .as_str()
                        .and_then(|path| disk.allowed_file(std::path::Path::new(path)))
                    {
                        disk.delete_pair(&name);
                    }
                } else if matches!(
                    request,
                    Request::Delete { .. }
                        | Request::DeleteChat { .. }
                        | Request::DeleteTerminal { .. }
                        | Request::DeleteChatTerminal { .. }
                ) {
                    // A root replacement must not redirect a deletion intended for the old directory.
                    return Ok(Some(output));
                }
                Ok(None)
            });
            match attempt {
                Ok(Some(output)) => return Ok(output),
                Ok(None) => continue,
                Err(error) => return Ok(request.if_unavailable(&error.to_string())),
            }
        }
        Ok(request.if_unavailable("The temporary directory changed while saving tool output."))
    })
    .await
    .map_err(|error| error.to_string())?;
    app.state::<AppLock>().require_unlocked()?;
    result
}

fn operate(
    app: &AppHandle,
    state: &ToolOutputs,
    disk: &Disk<'_>,
    request: &Request,
    lease: Option<Lease>,
) -> Value {
    match request {
        Request::DeleteChat { chat_session_id } => {
            return deleted(disk.delete_owned(Some(chat_session_id), None));
        }
        Request::DeleteTerminal {
            terminal_session_id,
        } => return deleted(disk.delete_owned(None, Some(terminal_session_id))),
        Request::DeleteChatTerminal {
            chat_session_id,
            terminal_session_id,
        } => {
            return deleted(disk.delete_owned(Some(chat_session_id), Some(terminal_session_id)));
        }
        Request::Delete { path } => {
            return json!({ "ok": disk.allowed_file(path).is_some_and(|name| disk.delete_pair(&name)) });
        }
        _ => {}
    }

    let Ok(key) = disk.signing_key(app) else {
        return request.if_unavailable(STORAGE_ERROR);
    };
    let now = now_ms();
    match request {
        Request::Status => json!({ "durable": true }),
        Request::Write {
            record: value,
            content,
        } => {
            let Some((record, lease)) = Record::parse(value).zip(lease) else {
                return failed(WRITE_LIMIT_ERROR);
            };
            if let Err(error) = state.0.lock().unwrap().validate(&record, lease, false) {
                return failed(error);
            }
            let bytes: Vec<_> = content.encode_utf16().flat_map(u16::to_le_bytes).collect();
            let entry = match disk.write(record, value.clone(), &bytes, &key) {
                Ok(entry) => entry,
                Err(error) => return failed(&error.to_string()),
            };
            let name = entry.content_file();
            disk.enforce_quota(&key);
            if let Err(error) = state.0.lock().unwrap().validate(&entry.record, lease, true) {
                disk.delete_pair(name);
                return failed(error);
            }
            if disk.read_entry(name, &key).is_none() {
                return failed(QUOTA_ERROR);
            }
            let path = disk.path(name);
            let manifest = disk.manifest_path(name);
            json!({ "ok": true, "path": path, "manifestPath": manifest })
        }
        Request::Read { path, request } => {
            let Some(name) = disk.allowed_file(path) else {
                return Value::Null;
            };
            let Some(mut entry) = disk.read_entry(&name, &key) else {
                return Value::Null;
            };
            let lease = state.0.lock().unwrap().lease(&entry.record.chat);
            if state
                .0
                .lock()
                .unwrap()
                .validate(&entry.record, lease, false)
                .is_err()
            {
                return Value::Null;
            }
            let Some(bytes) = disk.live_bytes(&entry, now) else {
                return Value::Null;
            };
            let units: Vec<_> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect();
            let content = String::from_utf16_lossy(&units);
            let result = request
                .as_ref()
                .filter(|request| !request.is_null())
                .map_or_else(
                    || json!(&content),
                    |request| chunks::read(&content, request),
                );
            if state
                .0
                .lock()
                .unwrap()
                .validate(&entry.record, lease, false)
                .is_err()
            {
                return Value::Null;
            }
            disk.touch(&mut entry, &key, now_ms());
            if state
                .0
                .lock()
                .unwrap()
                .validate(&entry.record, lease, false)
                .is_err()
            {
                return Value::Null;
            }
            result
        }
        Request::Restore {
            handle_id,
            chat_session_id,
        } => {
            let Some(lease) = lease else {
                return Value::Null;
            };
            let Some(mut entry) = disk.entries(&key).find(|entry| {
                entry.record.handle == *handle_id && entry.record.chat == *chat_session_id
            }) else {
                return Value::Null;
            };
            if state
                .0
                .lock()
                .unwrap()
                .validate(&entry.record, lease, false)
                .is_err()
                || disk.live_bytes(&entry, now).is_none()
            {
                return Value::Null;
            }
            disk.touch(&mut entry, &key, now_ms());
            if state
                .0
                .lock()
                .unwrap()
                .validate(&entry.record, lease, false)
                .is_err()
            {
                return Value::Null;
            }
            json!({ "path": disk.path(entry.content_file()), "record": entry.record_value() })
        }
        _ => Value::Null,
    }
}

pub(crate) fn cleanup_later(app: AppHandle) {
    tauri::async_runtime::spawn_blocking(move || {
        let directories = app.state::<TempDirs>();
        let _: io::Result<()> = directories.with_directory(|root| {
            let disk = Disk::open(root)?;
            let key = disk.signing_key(&app).ok();
            disk.cleanup(key.as_ref(), now_ms());
            Ok(())
        });
    });
}

fn failed(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn deleted(count: usize) -> Value {
    json!({ "deletedCount": count })
}
