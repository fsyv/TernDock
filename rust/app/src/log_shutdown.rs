use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::oneshot;
use uuid::Uuid;

const FINALIZER_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct PendingLogShutdown(Mutex<HashMap<String, Pending>>);

struct Pending {
    request: Uuid,
    complete: Option<oneshot::Sender<bool>>,
}

#[tauri::command]
pub fn session_logs_finalized(window: WebviewWindow, request: String, success: bool) {
    let Ok(id) = Uuid::parse_str(&request) else {
        return;
    };
    let state = window.state::<PendingLogShutdown>();
    let mut pending = state.0.lock().unwrap();
    if let Some(entry) = pending
        .get_mut(window.label())
        .filter(|entry| entry.request == id)
        && let Some(complete) = entry.complete.take()
    {
        let _ = complete.send(success);
    }
}

pub fn close_after_log_shutdown(app: AppHandle, label: String) {
    let Some(window) = app.get_webview_window(&label) else {
        return;
    };
    let Some((request, completed)) = reserve(&app, &label) else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        if !app
            .state::<crate::editor_window::EditorWindows>()
            .permit_owner_close(&app, &label)
            .await
        {
            app.state::<PendingLogShutdown>()
                .0
                .lock()
                .unwrap()
                .remove(&label);
            return;
        }
        finalize(&window, request, completed).await;
        // Bypass CloseRequested after completing the finalizer handshake.
        if let Err(error) = window.destroy() {
            eprintln!("Could not close window {label}: {error}");
        }
        app.state::<PendingLogShutdown>()
            .0
            .lock()
            .unwrap()
            .remove(&label);
    });
}

fn reserve(app: &AppHandle, label: &str) -> Option<(Uuid, oneshot::Receiver<bool>)> {
    let request = Uuid::new_v4();
    let (complete, completed) = oneshot::channel();
    let state = app.state::<PendingLogShutdown>();
    let mut pending = state.0.lock().unwrap();
    if pending.contains_key(label) {
        return None;
    }
    pending.insert(
        label.to_owned(),
        Pending {
            request,
            complete: Some(complete),
        },
    );
    Some((request, completed))
}

async fn finalize(window: &WebviewWindow, request: Uuid, completed: oneshot::Receiver<bool>) {
    let label = window.label();
    let emitted = window.emit_to(label, "netcatty:finalize-session-logs", request.to_string());
    if emitted.is_ok() {
        match tokio::time::timeout(FINALIZER_TIMEOUT, completed).await {
            Ok(Ok(true)) => {}
            Ok(Ok(false)) => eprintln!("A session log finalizer failed for {label}"),
            Ok(Err(_)) | Err(_) => eprintln!("Session log finalizers did not complete for {label}"),
        }
    }
    window
        .state::<crate::ssh::sftp::transfers::Transfers>()
        .settle_window(label)
        .await;
}

#[cfg(windows)]
pub(crate) async fn finalize_for_update(app: &AppHandle, labels: &[String]) {
    futures_util::future::join_all(labels.iter().map(|label| async move {
        let Some(window) = app.get_webview_window(label) else {
            return;
        };
        if let Some((request, completed)) = reserve(app, label) {
            finalize(&window, request, completed).await;
            app.state::<PendingLogShutdown>()
                .0
                .lock()
                .unwrap()
                .remove(label);
        }
    }))
    .await;
}
