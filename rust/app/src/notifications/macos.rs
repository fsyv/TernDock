use std::{collections::VecDeque, sync::Mutex, time::Duration};

use netcatty_macos_login::notifications as native;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tokio::sync::mpsc;

use super::{NotificationRequest, sanitize_notification};
use crate::{app_lock::AppLock, desktop_tray};

#[derive(Clone)]
struct Target {
    id: String,
    key: Option<String>,
    window: String,
    session: Option<String>,
}

#[derive(Default)]
struct Notifications(Mutex<VecDeque<Target>>);

impl Notifications {
    fn reserve(&self, target: Target) -> bool {
        let mut entries = self.0.lock().unwrap();
        if target.key.is_some() && entries.iter().any(|entry| entry.key == target.key) {
            return false;
        }
        if entries.len() == 128 {
            entries.pop_front();
        }
        entries.push_back(target);
        true
    }

    fn remove(&self, id: &str) {
        self.0.lock().unwrap().retain(|entry| entry.id != id);
    }
}

pub(crate) fn install(app: &AppHandle) {
    let handle = app.clone();
    if native::install(move |id| {
        let app = handle.clone();
        let _ = handle.run_on_main_thread(move || {
            let Some(notifications) = app.try_state::<Notifications>() else {
                return;
            };
            let target = notifications
                .0
                .lock()
                .unwrap()
                .iter()
                .find(|item| item.id == id)
                .cloned();
            let unlocked = app.state::<AppLock>().require_unlocked().is_ok();
            if unlocked
                && let Some(target) = target
                && let Some(window) = app.get_webview_window(&target.window)
            {
                if target.window == "main" {
                    let _ = desktop_tray::reveal_main(&app);
                } else {
                    let _ = window
                        .unminimize()
                        .and_then(|_| window.show())
                        .and_then(|_| window.set_focus());
                }
                if let Some(session) = target.session {
                    let _ = window.emit_to(window.label(), "netcatty:tray:focusSession", session);
                }
            } else {
                let _ = desktop_tray::reveal_main(&app);
            }
        });
    }) {
        app.manage(Notifications::default());
    }
}

fn blocked(window: &WebviewWindow, when_unfocused: bool) -> Option<&'static str> {
    let app = window.app_handle();
    if !desktop_tray::is_session_window(window.label())
        || app.get_webview_window(window.label()).is_none()
    {
        return Some("unavailable");
    }
    if app.state::<AppLock>().require_unlocked().is_err() {
        return Some("locked");
    }
    if when_unfocused
        && app
            .webview_windows()
            .values()
            .any(|w| w.is_focused().unwrap_or(false))
    {
        return Some("focused");
    }
    None
}

async fn wait_for_native(start: impl FnOnce(Box<dyn Fn(bool) + Send + Sync>)) -> bool {
    let (reply, mut receiver) = mpsc::channel(1);
    start(Box::new(move |ok| {
        let _ = reply.try_send(ok);
    }));
    matches!(
        tokio::time::timeout(Duration::from_secs(60), receiver.recv()).await,
        Ok(Some(true))
    )
}

#[tauri::command]
pub(crate) async fn show_notification(
    window: WebviewWindow,
    payload: NotificationRequest,
) -> Value {
    let Some(state) = window.try_state::<Notifications>() else {
        return json!({"shown": false, "reason": "unavailable"});
    };
    if let Some(reason) = blocked(&window, payload.when_unfocused) {
        return json!({"shown": false, "reason": reason});
    }
    let id = uuid::Uuid::new_v4().to_string();
    if !state.reserve(Target {
        id: id.clone(),
        key: payload.dedupe_key.filter(|key| !key.is_empty()),
        window: window.label().to_owned(),
        session: payload.session_id.filter(|id| !id.is_empty()),
    }) {
        return json!({"shown": false, "reason": "duplicate"});
    }

    // Never request permission during startup. Recheck focus and the app
    // lock after the user has responded, before sending any session text.
    let failure = if !wait_for_native(native::request_access).await {
        Some("permission")
    } else if let Some(reason) = blocked(&window, payload.when_unfocused) {
        Some(reason)
    } else {
        let title = sanitize_notification(payload.title.as_deref().unwrap_or_default(), 120);
        let body = sanitize_notification(payload.body.as_deref().unwrap_or_default(), 500);
        let title = if title.is_empty() { "TernDock" } else { &title };
        let sent = wait_for_native(|reply| native::submit(&id, title, &body, reply)).await;
        (!sent).then_some("delivery")
    };
    if let Some(reason) = failure {
        state.remove(&id);
        return json!({"shown": false, "reason": reason});
    }
    json!({"shown": true})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_notification_dedup_allows_retry_and_expires_old_targets() {
        let state = Notifications::default();
        let target = |n: usize| Target {
            id: n.to_string(),
            key: Some(format!("approval-{n}")),
            window: "main".into(),
            session: None,
        };
        assert!(state.reserve(target(0)));
        assert!(!state.reserve(target(0)));
        state.remove("0");
        assert!(state.reserve(target(0)));
        for i in 1..=128 {
            assert!(state.reserve(target(i)));
        }
        assert!(state.reserve(target(0)));
        assert_eq!(state.0.lock().unwrap().len(), 128);
    }
}
