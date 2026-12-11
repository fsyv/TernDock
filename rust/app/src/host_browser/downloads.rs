#[cfg(target_os = "linux")]
pub(super) mod linux;
#[cfg(not(any(target_os = "linux", windows)))]
pub(super) mod portable;
#[cfg(windows)]
pub(super) mod windows;

mod files;

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::panel::{self, Panels};
use crate::dialogs::{self, Options};

const MAX_DOWNLOADS: usize = 500;
const PROGRESS_INTERVAL: Duration = Duration::from_millis(200);
const SAVE_INTERVAL: Duration = Duration::from_secs(1);

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Download {
    id: String,
    host_id: String,
    filename: String,
    url: String,
    save_path: PathBuf,
    status: Status,
    received: u64,
    total: u64,
    started_at: i64,
    ended_at: Option<i64>,
    #[serde(skip_deserializing)]
    missing: bool,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Status {
    Waiting,
    Progressing,
    Completed,
    Cancelled,
    #[serde(other)]
    Interrupted,
}

impl Status {
    fn running(self) -> bool {
        matches!(self, Self::Waiting | Self::Progressing)
    }
}

struct Active {
    browser_id: String,
    stage: tempfile::TempDir,
    cancel: CancellationToken,
    done: CancellationToken,
    last_progress: Instant,
}

#[derive(Clone)]
pub(super) struct Transfer {
    id: String,
    path: PathBuf,
    cancel: CancellationToken,
    done: CancellationToken,
}

struct Records {
    items: Vec<Download>,
    active: HashMap<String, Active>,
    last_save: Instant,
}

pub(crate) struct Downloads {
    file: PathBuf,
    state: Mutex<Records>,
}

impl Downloads {
    pub(crate) fn load(file: PathBuf) -> Self {
        let entries = fs::read(&file)
            .ok()
            .and_then(|data| serde_json::from_slice::<Vec<Value>>(&data).ok())
            .unwrap_or_default();
        let mut items = Vec::with_capacity(entries.len().min(MAX_DOWNLOADS));
        for entry in entries.into_iter().take(MAX_DOWNLOADS) {
            let Ok(mut download) = serde_json::from_value::<Download>(entry) else {
                continue;
            };
            if download.id.is_empty() || download.host_id.is_empty() {
                continue;
            }
            if download.status.running() {
                download.status = Status::Interrupted;
            }
            items.push(download);
        }
        items.sort_by_key(|item| std::cmp::Reverse(item.started_at));
        Self {
            file,
            state: Mutex::new(Records {
                items,
                active: HashMap::new(),
                last_save: Instant::now(),
            }),
        }
    }

    fn save(&self, state: &mut Records) -> std::io::Result<()> {
        let parent = self
            .file
            .parent()
            .ok_or_else(|| std::io::Error::other("Missing download history directory"))?;
        fs::create_dir_all(parent)?;
        let mut output = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut output, &state.items)?;
        output.as_file().sync_all()?;
        output.persist(&self.file).map_err(|err| err.error)?;
        state.last_save = Instant::now();
        Ok(())
    }

    fn list(&self, host_id: &str) -> Vec<Download> {
        let mut items: Vec<_> = self
            .state
            .lock()
            .unwrap()
            .items
            .iter()
            .filter(|item| item.host_id == host_id)
            .cloned()
            .collect();
        for item in &mut items {
            item.missing = item.status == Status::Completed && !item.save_path.is_file();
        }
        items
    }

    fn begin(
        &self,
        browser: &Source,
        url: &str,
        filename: &str,
        total: u64,
    ) -> Result<Transfer, String> {
        let root = browser
            .app
            .path()
            .download_dir()
            .map_err(|error| error.to_string())?;
        fs::create_dir_all(&root).map_err(|error| error.to_string())?;
        let stage = tempfile::Builder::new()
            .prefix(".netcatty-browser-download-")
            .tempdir_in(&root)
            .map_err(|error| error.to_string())?;
        let filename = files::safe_name(filename);
        let path = stage.path().join(&filename);
        let id = Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let done = CancellationToken::new();
        let mut state = self.state.lock().unwrap();
        if state.active.len() >= MAX_DOWNLOADS {
            return Err("Too many active browser downloads".into());
        }
        let save_path = files::available_name(&root, &filename, |path| {
            state
                .items
                .iter()
                .any(|item| item.status.running() && item.save_path == path)
        })
        .map_err(|error| error.to_string())?;
        let record = Download {
            id: id.clone(),
            host_id: browser.host_id.clone(),
            filename: files::filename(&save_path),
            url: url.chars().take(4096).collect(),
            save_path,
            status: Status::Progressing,
            received: 0,
            total,
            started_at: timestamp(),
            ended_at: None,
            missing: false,
        };
        let expired = (state.items.len() >= MAX_DOWNLOADS).then(|| {
            let index = state
                .items
                .iter()
                .rposition(|item| !item.status.running())
                .unwrap();
            (index, state.items.remove(index))
        });
        state.items.insert(0, record);
        if let Err(error) = self.save(&mut state) {
            state.items.remove(0);
            if let Some((index, item)) = expired {
                state.items.insert(index, item);
            }
            return Err(error.to_string());
        }
        state.active.insert(
            id.clone(),
            Active {
                browser_id: browser.id.clone(),
                stage,
                cancel: cancel.clone(),
                done: done.clone(),
                last_progress: Instant::now(),
            },
        );
        Ok(Transfer {
            id,
            path,
            cancel,
            done,
        })
    }

    fn progress(&self, id: &str, received: u64, total: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.active.get_mut(id) else {
            return false;
        };
        let notify = active.last_progress.elapsed() >= PROGRESS_INTERVAL;
        if notify {
            active.last_progress = Instant::now();
        }
        let Some(item) = state.items.iter_mut().find(|item| item.id == id) else {
            return false;
        };
        let changed = item.received != received || item.total != total;
        item.received = received;
        item.total = total;
        if changed && state.last_save.elapsed() >= SAVE_INTERVAL {
            let _ = self.save(&mut state);
        }
        notify && changed
    }

    fn finish(&self, transfer: &Transfer, completed: bool, received: u64, total: u64) -> bool {
        let mut state = self.state.lock().unwrap();
        let Some(active) = state.active.remove(&transfer.id) else {
            return false;
        };
        active.done.cancel();
        let Some(index) = state.items.iter().position(|item| item.id == transfer.id) else {
            return false;
        };
        let item = &state.items[index];
        let publish = completed && !active.cancel.is_cancelled();
        let result = publish.then(|| {
            files::publish(&transfer.path, &item.save_path, |path| {
                state.items.iter().any(|item| {
                    item.id != transfer.id && item.status.running() && item.save_path == path
                })
            })
        });
        let item = &mut state.items[index];
        item.status = if let Some(Ok((path, size))) = result {
            item.filename = files::filename(&path);
            item.save_path = path;
            item.received = size;
            item.total = if total == 0 { size } else { total };
            Status::Completed
        } else {
            item.received = item.received.max(received);
            item.total = item.total.max(total);
            if active.cancel.is_cancelled() {
                Status::Cancelled
            } else {
                Status::Interrupted
            }
        };
        item.ended_at = Some(timestamp());
        let _ = self.save(&mut state);
        drop(active.stage);
        true
    }

    fn completed(&self, host: &str, id: &str) -> Result<PathBuf, String> {
        let state = self.state.lock().unwrap();
        state
            .items
            .iter()
            .find(|item| item.host_id == host && item.id == id && item.status == Status::Completed)
            .map(|item| item.save_path.clone())
            .filter(|path| path.is_absolute() && path.is_file())
            .ok_or_else(|| "File moved or deleted".into())
    }

    fn cancel(&self, host: &str, id: &str) -> Result<bool, String> {
        let state = self.state.lock().unwrap();
        if state
            .items
            .iter()
            .any(|item| item.host_id == host && item.id == id)
            && let Some(active) = state.active.get(id)
        {
            active.cancel.cancel();
            return Ok(true);
        }
        Err("Download is no longer active".into())
    }

    pub(super) fn cancel_panel(&self, browser_id: &str) -> Vec<CancellationToken> {
        self.state
            .lock()
            .unwrap()
            .active
            .values()
            .filter(|active| active.browser_id == browser_id)
            .map(|active| {
                active.cancel.cancel();
                active.done.clone()
            })
            .collect()
    }

    fn remove(&self, host: &str, id: Option<&str>) -> Result<bool, String> {
        let mut state = self.state.lock().unwrap();
        let before = state.items.clone();
        state.items.retain(|item| {
            item.host_id != host || item.status.running() || id.is_some_and(|id| item.id != id)
        });
        if state.items.len() == before.len() {
            return Ok(false);
        }
        if let Err(error) = self.save(&mut state) {
            state.items = before;
            return Err(error.to_string());
        }
        Ok(true)
    }
}

#[derive(Clone)]
pub(super) struct Source {
    pub(super) app: AppHandle,
    pub(super) id: String,
    pub(super) host_id: String,
    pub(super) tab_id: String,
}

impl Source {
    fn notify(&self, started: Option<&str>) {
        notify(
            &self.app,
            &self.host_id,
            started.map(|id| (self.id.as_str(), id)),
        );
    }

    pub(super) fn begin(&self, url: &str, filename: &str, total: u64) -> Result<Transfer, String> {
        if !self
            .app
            .state::<Panels>()
            .can_download(&self.id, &self.tab_id, &self.host_id)
        {
            return Err("The host browser is unavailable".into());
        }
        let transfer = self
            .app
            .state::<Downloads>()
            .begin(self, url, filename, total)?;
        self.app
            .state::<Panels>()
            .download_started(&self.id, &self.tab_id);
        self.notify(Some(&transfer.id));
        Ok(transfer)
    }

    pub(super) fn progress(&self, transfer: &Transfer, received: u64, total: u64) {
        if self
            .app
            .state::<Downloads>()
            .progress(&transfer.id, received, total)
        {
            self.notify(None);
        }
    }

    pub(super) fn finish(&self, transfer: &Transfer, completed: bool, received: u64, total: u64) {
        if self
            .app
            .state::<Downloads>()
            .finish(transfer, completed, received, total)
        {
            self.notify(None);
        }
    }
}

fn notify(app: &AppHandle, host_id: &str, started: Option<(&str, &str)>) {
    let items = app.state::<Downloads>().list(host_id);
    app.state::<Panels>()
        .emit_downloads(host_id, json!(items), started);
}

fn timestamp() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

#[tauri::command]
pub(crate) async fn list_host_browser_panel_downloads(
    window: WebviewWindow,
    browser_id: String,
) -> Result<Vec<Download>, String> {
    let host_id = panel::owned_host(&window, &browser_id)?;
    tauri::async_runtime::spawn_blocking(move || window.state::<Downloads>().list(&host_id))
        .await
        .map_err(|error| error.to_string())
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub(crate) enum Command {
    OpenFolder,
    Clear,
    Cancel { id: String },
    Remove { id: String },
    Open { id: String },
    Reveal { id: String },
    SaveAs { id: String },
}

#[tauri::command]
pub(crate) async fn command_host_browser_panel_download(
    window: WebviewWindow,
    browser_id: String,
    command: Command,
) -> Result<bool, String> {
    let host = panel::owned_host(&window, &browser_id)?;
    if let Command::SaveAs { id } = command {
        let source = window.state::<Downloads>().completed(&host, &id)?;
        let Some(destination) =
            dialogs::select_path(window, Options::save_file(source.clone(), vec![])).await?
        else {
            return Ok(false);
        };
        return tauri::async_runtime::spawn_blocking(move || {
            if source != destination {
                files::save_as(&source, &destination).map_err(|error| error.to_string())?;
            }
            Ok(true)
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = window.state::<Downloads>();
        match command {
            Command::OpenFolder => {
                let path = window
                    .path()
                    .download_dir()
                    .map_err(|error| error.to_string())?;
                crate::open_file::open_default(&path).map_err(|error| error.to_string())?;
            }
            Command::Clear | Command::Remove { .. } => {
                let id = match &command {
                    Command::Remove { id } => Some(id.as_str()),
                    _ => None,
                };
                let changed = state.remove(&host, id)?;
                if changed {
                    notify(window.app_handle(), &host, None);
                }
                return Ok(changed || id.is_none());
            }
            Command::Cancel { id } => return state.cancel(&host, &id),
            Command::Open { id } => {
                crate::open_file::open_default(&state.completed(&host, &id)?)
                    .map_err(|error| error.to_string())?;
            }
            Command::Reveal { id } => {
                files::reveal(&state.completed(&host, &id)?).map_err(|error| error.to_string())?;
            }
            Command::SaveAs { .. } => unreachable!("save dialog handled before blocking"),
        }
        Ok(true)
    })
    .await
    .map_err(|error| error.to_string())?
}
