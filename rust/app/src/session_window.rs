use std::{collections::HashMap, sync::Mutex, time::Duration};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, WindowEvent};
use tokio::sync::oneshot;
use uuid::Uuid;

use crate::{app_lock::AppLock, desktop_window, log_shutdown, release_window_services};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWindowPayload {
    title: Option<String>,
    source_session: Value,
    local_shell_type: Option<String>,
}

struct Pending {
    payload: SessionWindowPayload,
    delivered: oneshot::Sender<()>,
}

#[derive(Default)]
pub struct SessionWindows(Mutex<HashMap<String, Pending>>);

#[tauri::command]
pub async fn open_session_window(window: WebviewWindow, payload: SessionWindowPayload) -> Value {
    let result = open(&window, payload).await;
    match result {
        Ok(()) => json!({ "success": true }),
        Err(error) => json!({ "success": false, "error": error }),
    }
}

async fn open(window: &WebviewWindow, mut payload: SessionWindowPayload) -> Result<(), String> {
    window.state::<AppLock>().require_unlocked()?;
    if !payload.source_session.is_object() {
        return Err("Invalid session payload".into());
    }
    let title = payload
        .title
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("TernDock")
        .to_owned();
    payload.title = Some(title.clone());
    let app = window.app_handle();
    let label = format!("session-window-{}", Uuid::new_v4());
    let (delivered, ready) = oneshot::channel();
    let state = app.state::<SessionWindows>();
    state
        .0
        .lock()
        .unwrap()
        .insert(label.clone(), Pending { payload, delivered });

    let peer = desktop_window(app, &label, "index.html#/session-window")
        .title(title)
        .center()
        .inner_size(1400.0, 900.0)
        .min_inner_size(960.0, 540.0)
        .visible(false)
        .build()
        .map_err(|error| {
            state.0.lock().unwrap().remove(&label);
            error.to_string()
        })?;
    let handle = app.clone();
    let peer_label = label.clone();
    peer.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            log_shutdown::close_after_log_shutdown(handle.clone(), peer_label.clone());
        }
        WindowEvent::Destroyed => {
            handle
                .state::<SessionWindows>()
                .0
                .lock()
                .unwrap()
                .remove(&peer_label);
            release_window_services(&handle, &peer_label);
        }
        _ => {}
    });

    if let Ok(Ok(())) = tokio::time::timeout(Duration::from_secs(8), ready).await {
        return Ok(());
    }

    state.0.lock().unwrap().remove(&label);
    if app.get_webview_window(&label).is_some() {
        let _ = peer.destroy();
    }
    Err("The new window did not receive the session".into())
}

#[tauri::command]
pub fn session_window_payload(window: WebviewWindow) -> Option<SessionWindowPayload> {
    window
        .state::<SessionWindows>()
        .0
        .lock()
        .unwrap()
        .get(window.label())
        .map(|entry| entry.payload.clone())
}

#[tauri::command]
pub fn session_window_delivered(window: WebviewWindow) {
    if let Some(entry) = window
        .state::<SessionWindows>()
        .0
        .lock()
        .unwrap()
        .remove(window.label())
    {
        let _ = entry.delivered.send(());
    }
}
