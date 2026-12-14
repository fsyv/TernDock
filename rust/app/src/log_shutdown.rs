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
    window
        .state::<PendingLogShutdown>()
        .acknowledge(window.label(), &request, success);
}

impl PendingLogShutdown {
    fn acknowledge(&self, label: &str, request: &str, success: bool) {
        let Ok(id) = Uuid::parse_str(request) else {
            return;
        };
        let mut pending = self.0.lock().unwrap();
        if let Some(entry) = pending.get_mut(label).filter(|entry| entry.request == id)
            && let Some(complete) = entry.complete.take()
        {
            let _ = complete.send(success);
        }
    }

    fn reserve(&self, label: &str) -> Option<(Uuid, oneshot::Receiver<bool>)> {
        let mut pending = self.0.lock().unwrap();
        if pending.contains_key(label) {
            return None;
        }
        let request = Uuid::new_v4();
        let (complete, completed) = oneshot::channel();
        pending.insert(
            label.to_owned(),
            Pending {
                request,
                complete: Some(complete),
            },
        );
        Some((request, completed))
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
    app.state::<PendingLogShutdown>().reserve(label)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finalization_matches_window_and_request_and_settles_only_once() {
        let state = PendingLogShutdown::default();
        let (request, mut main) = state.reserve("main").unwrap();
        let (other, mut moved) = state.reserve("session-window-1").unwrap();
        assert!(state.reserve("main").is_none());
        state.acknowledge("main", "bad-id", true);
        state.acknowledge("main", &other.to_string(), true);
        state.acknowledge("session-window-1", &request.to_string(), true);
        assert_eq!(main.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        assert_eq!(moved.try_recv(), Err(oneshot::error::TryRecvError::Empty));
        state.acknowledge("main", &request.to_string(), false);
        state.acknowledge("main", &request.to_string(), true);
        state.acknowledge("session-window-1", &other.to_string(), true);
        assert!(!main.try_recv().unwrap());
        assert!(moved.try_recv().unwrap());
        assert!(state.reserve("main").is_none());
    }
}
