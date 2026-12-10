pub(crate) mod handoff;
mod placement;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow, WindowEvent};
use uuid::Uuid;

use crate::terminal::flow::{self, OutputFlow};
use crate::{app_lock::AppLock, desktop_window, log_shutdown, release_window_services};
use handoff::{Attachment, Replies, Restoration};
use placement::{Rect, frame};

#[derive(Default)]
pub struct TerminalPopups(Mutex<Popups>, Replies);

#[derive(Default)]
struct Popups {
    windows: HashMap<String, Popup>,
    restoring: HashMap<String, Restoration>,
}

struct Popup {
    id: String,
    owner: String,
    reuse_session: Option<String>,
    pending: Option<PopupRequest>,
    attach: Option<Arc<Attachment>>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PopupRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    popup_id: Option<String>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    icon: Option<Value>,
    parent_session_id: String,
    source_session: Value,
    startup_command: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    avoid_client_rect: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    local_shell_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    attach_session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    move_session: Option<bool>,
    #[serde(default, skip_deserializing, skip_serializing_if = "Option::is_none")]
    attach_authorization: Option<Uuid>,
}

impl TerminalPopups {
    pub(crate) fn reuse_owner(&self, child: &str, session_id: &str) -> Option<String> {
        let popups = self.0.lock().ok()?;
        let popup = popups.windows.get(child)?;
        (popup.reuse_session.as_deref() == Some(session_id)).then(|| popup.owner.clone())
    }

    fn attachment(&self, label: &str, id: &str) -> Option<Arc<Attachment>> {
        let popups = self.0.lock().ok()?;
        popups
            .windows
            .get(label)?
            .attach
            .as_ref()
            .filter(|entry| entry.session == id)
            .cloned()
    }

    fn home_attachment(&self, owner: &str, id: &str) -> Option<Arc<Attachment>> {
        let popups = self.0.lock().ok()?;
        popups
            .windows
            .values()
            .filter_map(|popup| popup.attach.as_ref())
            .find(|entry| entry.home == owner && entry.session == id)
            .or_else(|| {
                popups
                    .restoring
                    .get(id)
                    .map(|restore| &restore.attachment)
                    .filter(|entry| entry.home == owner)
            })
            .cloned()
    }

    pub(crate) fn attach_flow(&self, label: &str, id: &str) -> Option<Arc<OutputFlow>> {
        self.attachment(label, id)
            .map(|entry| Arc::clone(&entry.flow))
    }

    pub(crate) fn home_flow(&self, label: &str, id: &str) -> Option<Arc<OutputFlow>> {
        self.home_attachment(label, id)
            .map(|entry| Arc::clone(&entry.flow))
    }
}

#[tauri::command]
pub async fn open_terminal_popup(window: WebviewWindow, payload: PopupRequest) -> Value {
    match open(&window, payload).await {
        Ok((id, reused)) => json!({ "success": true, "popupId": id, "reused": reused }),
        Err(error) => json!({ "success": false, "error": error }),
    }
}

async fn open(window: &WebviewWindow, mut payload: PopupRequest) -> Result<(String, bool), String> {
    window.state::<AppLock>().require_unlocked()?;
    if !payload.source_session.is_object() {
        return Err("The terminal popup is missing its source session".into());
    }

    let generated_id = Uuid::new_v4();
    let id = payload
        .popup_id
        .take()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| generated_id.to_string());
    let label = format!("terminal-popup-{generated_id}");
    let title = payload.title.trim();
    let title = if title.is_empty() { "Terminal" } else { title }.to_owned();
    let reuse_session = payload
        .source_session
        .get("reuseConnectionFromSessionId")
        .and_then(Value::as_str)
        .filter(|source| *source == payload.parent_session_id)
        .map(str::to_owned);
    #[cfg(windows)]
    let zoom = if payload.avoid_client_rect.is_some() {
        crate::desktop_zoom::factor(window).await
    } else {
        1.0
    };
    #[cfg(not(windows))]
    let zoom = 1.0;
    let bounds = frame(window, payload.avoid_client_rect, zoom);
    payload.popup_id = Some(id.clone());
    payload.title = title.clone();
    let app = window.app_handle();
    let registry = app.state::<TerminalPopups>();
    let (attach, existing) = {
        let mut popups = registry.0.lock().map_err(|error| error.to_string())?;
        let entries = &mut popups.windows;
        let existing = payload.attach_session_id.as_deref().and_then(|session| {
            entries.iter().find_map(|(label, popup)| {
                let attach = popup.attach.as_ref()?;
                (popup.owner == window.label()
                    && attach.session == session
                    && app.get_webview_window(label).is_some())
                .then(|| (label.clone(), popup.id.clone(), Arc::clone(attach)))
            })
        });
        if let Some(existing) = existing {
            (None, Some(existing))
        } else {
            if entries.values().any(|popup| popup.id == id) {
                return Err("Terminal popup ID is already active".into());
            }
            let attach = if let Some(session) = payload
                .attach_session_id
                .clone()
                .filter(|session| !session.is_empty())
            {
                if entries
                    .values()
                    .filter_map(|popup| popup.attach.as_ref())
                    .any(|entry| entry.session == session)
                {
                    return Err("Terminal session is already attaching to a popup".into());
                }
                let flow = flow::for_session(app, window.label(), &session)
                    .ok_or("Terminal session not found")?;
                let attach = Arc::new(Attachment::new(
                    session,
                    window.label().into(),
                    payload.move_session == Some(true),
                    flow,
                ));
                payload.attach_authorization = Some(attach.grant);
                Some(attach)
            } else {
                None
            };
            entries.insert(
                label.clone(),
                Popup {
                    id: id.clone(),
                    owner: window.label().into(),
                    reuse_session,
                    pending: Some(payload),
                    attach: attach.clone(),
                },
            );
            (attach, None)
        }
    };

    if let Some((label, id, attach)) = existing {
        if attach.moved {
            attach.ready().await?;
        }
        if let Some(popup) = app.get_webview_window(&label) {
            let _ = popup.show().and_then(|_| popup.set_focus());
        }
        return Ok((id, true));
    }

    let builder = desktop_window(app, &label, "index.html#/terminal-popup")
        .title(title)
        .visible(attach.as_ref().is_none_or(|attach| !attach.moved));
    let builder = if let Some(bounds) = bounds {
        builder
            .position(bounds.x, bounds.y)
            .inner_size(bounds.width, bounds.height)
            .min_inner_size(480.0_f64.min(bounds.width), 320.0_f64.min(bounds.height))
    } else {
        builder
            .center()
            .inner_size(920.0, 580.0)
            .min_inner_size(480.0, 320.0)
    };
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true)
        .traffic_light_position(tauri::LogicalPosition::new(12.0, 12.0));

    let popup = match builder.build() {
        Ok(popup) => popup,
        Err(error) => {
            if let Ok(mut popups) = registry.0.lock() {
                popups.windows.remove(&label);
            }
            return Err(error.to_string());
        }
    };
    let app = app.clone();
    let event_app = app.clone();
    let event_label = label.clone();
    popup.on_window_event(move |event| match event {
        WindowEvent::CloseRequested { api, .. } => {
            api.prevent_close();
            let attach = event_app
                .state::<TerminalPopups>()
                .0
                .lock()
                .ok()
                .and_then(|popups| popups.windows.get(&event_label)?.attach.clone());
            if let Some(attach) = attach {
                attach.handle_close(&event_app, &event_label);
            } else {
                log_shutdown::close_after_log_shutdown(event_app.clone(), event_label.clone());
            }
        }
        WindowEvent::Destroyed => {
            handoff::popup_destroyed(&event_app, &event_label);
            release_window_services(&event_app, &event_label);
        }
        _ => {}
    });
    if let Some(attach) = attach.filter(|attach| attach.moved) {
        if let Err(error) = attach.ready().await {
            let _ = popup.destroy();
            return Err(error);
        }
        popup.show().map_err(|error| error.to_string())?;
        let _ = popup.set_focus();
    }
    Ok((id, false))
}

#[tauri::command]
pub fn terminal_popup_config(window: WebviewWindow) -> Option<PopupRequest> {
    window
        .state::<TerminalPopups>()
        .0
        .lock()
        .ok()?
        .windows
        .get_mut(window.label())?
        .pending
        .take()
}

#[tauri::command]
pub async fn close_terminal_popup(window: WebviewWindow, popup_id: String) -> Value {
    let registry = window.state::<TerminalPopups>();
    let label = registry.0.lock().ok().and_then(|popups| {
        popups
            .windows
            .iter()
            .find(|(label, popup)| {
                popup.id == popup_id
                    && (popup.owner == window.label() || label.as_str() == window.label())
            })
            .map(|(label, _)| label.clone())
    });
    if let Some(label) = label
        && let Some(popup) = window.app_handle().get_webview_window(&label)
    {
        return match popup.close() {
            Ok(()) => json!({ "success": true }),
            Err(error) => json!({ "success": false, "error": error.to_string() }),
        };
    }
    json!({ "success": false, "error": "Terminal popup not found" })
}

pub fn close_children(app: &AppHandle, owner: &str) {
    let registry = app.state::<TerminalPopups>();
    registry.1.drop_window(owner);
    let children = registry
        .0
        .lock()
        .map(|mut popups| {
            popups
                .restoring
                .retain(|_, restore| restore.attachment.home != owner);
            popups
                .windows
                .iter()
                .filter(|(label, popup)| {
                    popup.owner == owner
                        && !popup
                            .attach
                            .as_ref()
                            .is_some_and(|entry| entry.moved && entry.flow.attached_to(label))
                })
                .map(|(label, _)| label.clone())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    for label in children {
        if let Some(window) = app.get_webview_window(&label) {
            let _ = window.close();
        }
    }
}
