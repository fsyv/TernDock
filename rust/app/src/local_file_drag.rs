use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Component, Path, PathBuf, Prefix};
use std::sync::{Arc, Mutex};

use netcatty_windows_webview::file_drag::{drag_files, gesture_active};
use serde::{Deserialize, Serialize};
use tauri::{Manager, WebviewWindow};
use tokio::sync::oneshot;

use crate::app_lock::AppLock;

const NEW_GESTURE: &str = "Start a new mouse drag to share local files";
const ENDED: &str = "The drag ended before the files were ready. Please drag again.";

#[derive(Default)]
pub(crate) struct LocalFileDrags(Mutex<HashMap<String, Arc<Pending>>>);

struct Pending {
    id: String,
}

impl LocalFileDrags {
    fn begin(&self, window: &str, id: String) -> Arc<Pending> {
        let request = Arc::new(Pending { id });
        self.0
            .lock()
            .unwrap()
            .insert(window.into(), request.clone());
        request
    }

    fn pending(&self, window: &str, request: &Arc<Pending>) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(window)
            .is_some_and(|current| Arc::ptr_eq(current, request))
    }

    fn finish(&self, window: &str, request: &Arc<Pending>) {
        let mut active = self.0.lock().unwrap();
        if active
            .get(window)
            .is_some_and(|current| Arc::ptr_eq(current, request))
        {
            active.remove(window);
        }
    }

    pub(crate) fn cancel_window(&self, window: &str) {
        self.0.lock().unwrap().remove(window);
    }

    pub(crate) fn cancel_all(&self) {
        self.0.lock().unwrap().clear();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DragRequest {
    request_id: String,
    paths: Vec<String>,
}

#[derive(Serialize)]
pub(crate) struct Reply {
    started: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl Reply {
    fn cancelled() -> Self {
        Self {
            started: false,
            error: None,
        }
    }
    fn failed(error: impl ToString) -> Self {
        Self {
            started: false,
            error: Some(error.to_string()),
        }
    }
}

fn authorized(window: &WebviewWindow) -> bool {
    let label = window.label();
    label == "main" || label.starts_with("session-window-") || label.starts_with("editor-window-")
}

#[tauri::command]
pub(crate) fn cancel_local_file_drag(window: WebviewWindow, request_id: String) {
    if !authorized(&window) {
        return;
    }
    let drags = window.state::<LocalFileDrags>();
    let mut active = drags.0.lock().unwrap();
    if active
        .get(window.label())
        .is_some_and(|pending| pending.id == request_id)
    {
        active.remove(window.label());
    }
}

#[tauri::command]
pub(crate) async fn start_local_file_drag(window: WebviewWindow, request: DragRequest) -> Reply {
    if !authorized(&window) {
        return Reply::failed("Unauthorized local file drag sender");
    }
    if let Err(error) = window.state::<AppLock>().require_unlocked() {
        return Reply::failed(error);
    }
    let hwnd = match window.hwnd() {
        Ok(hwnd) => hwnd.0 as isize,
        Err(error) => return Reply::failed(error),
    };
    if !gesture_active(hwnd) {
        return Reply::failed(NEW_GESTURE);
    }
    let paths = match validate(&request) {
        Ok(paths) => paths,
        Err(error) => return Reply::failed(error),
    };
    let pending = window
        .state::<LocalFileDrags>()
        .begin(window.label(), request.request_id);
    let worker = window.clone();
    let request = pending.clone();
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = worker.state::<LocalFileDrags>();
        for path in &paths {
            match fs::metadata(path) {
                Ok(info) if info.is_file() || info.is_dir() => {}
                Ok(_) => return Err(Reply::failed("Only files and folders can be dragged")),
                Err(error) => return Err(Reply::failed(error)),
            }
            if !state.pending(worker.label(), &request) {
                return Err(Reply::cancelled());
            }
            if !gesture_active(hwnd) {
                return Err(Reply::failed(ENDED));
            }
        }
        Ok(paths)
    })
    .await;
    let result = match result {
        Ok(Ok(paths)) => {
            let (response, answer) = oneshot::channel();
            let app_window = window.clone();
            let request = pending.clone();
            match window.run_on_main_thread(move || {
                let reply = start_native(&app_window, &request, hwnd, &paths);
                let _ = response.send(reply);
            }) {
                Ok(()) => answer.await.unwrap_or_else(Reply::failed),
                Err(error) => Reply::failed(error),
            }
        }
        Ok(Err(reply)) => reply,
        Err(error) => Reply::failed(error),
    };
    window
        .state::<LocalFileDrags>()
        .finish(window.label(), &pending);
    result
}

fn start_native(
    window: &WebviewWindow,
    pending: &Arc<Pending>,
    hwnd: isize,
    paths: &[PathBuf],
) -> Reply {
    if !window
        .state::<LocalFileDrags>()
        .pending(window.label(), pending)
    {
        return Reply::cancelled();
    }
    if let Err(error) = window.state::<AppLock>().require_unlocked() {
        return Reply::failed(error);
    }
    if !gesture_active(hwnd) {
        return Reply::failed(ENDED);
    }
    match drag_files(hwnd, paths, || {
        window.state::<AppLock>().require_unlocked().is_ok()
            && window
                .state::<LocalFileDrags>()
                .pending(window.label(), pending)
    }) {
        Ok(true) => Reply {
            started: true,
            error: None,
        },
        Ok(false) => Reply::cancelled(),
        Err(error) => Reply::failed(error),
    }
}

fn validate(request: &DragRequest) -> Result<Vec<PathBuf>, &'static str> {
    if request.request_id.is_empty()
        || request.request_id.encode_utf16().count() > 128
        || request.paths.is_empty()
        || request.paths.len() > 4096
    {
        return Err("Invalid local file drag request");
    }
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for value in &request.paths {
        let path = Path::new(value);
        if value.contains('\0') || !path.has_root() {
            return Err("Drag paths must be absolute filesystem paths");
        }
        if !matches!(path.components().next(), Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::UNC(..)))
        {
            return Err("Drag paths must identify a drive or a network share");
        }
        if seen.insert(value) {
            files.push(path.to_owned());
        }
    }
    Ok(files)
}
