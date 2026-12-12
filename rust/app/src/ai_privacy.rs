use std::{
    net::IpAddr,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use rquickjs::{Context, Function, Runtime, function::Func};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, WebviewWindow};
use tokio::sync::{mpsc, oneshot};

type Work = (String, String, oneshot::Sender<Value>);

pub struct AiPrivacy(Option<mpsc::Sender<Work>>);

impl AiPrivacy {
    pub fn start(app: &AppHandle) -> Self {
        let Some(asset) = app.asset_resolver().get("rust-host/ai-privacy.js".into()) else {
            return Self(None);
        };
        let (sender, receiver) = mpsc::channel(32);
        let worker = std::thread::Builder::new()
            .name("AI privacy".into())
            .spawn(move || {
                let _ = run_worker(asset.bytes, receiver);
            });
        Self(worker.ok().map(|_| sender))
    }

    pub(crate) async fn request(&self, operation: String, payload: Value) -> Value {
        let available = || json!({"ok": false, "error": "AI privacy service is unavailable"});
        let Some(worker) = self.0.as_ref() else {
            return available();
        };
        let text = payload.to_string();
        if text.len() > 8 * 1024 * 1024 {
            return json!({"ok": false, "error": "AI privacy could not safely process this value"});
        }
        let (response, result) = oneshot::channel();
        let work = (operation, text, response);
        let queued = if matches!(work.0.as_str(), "configure" | "syncNoteGrants") {
            worker.send(work).await.is_ok()
        } else {
            worker.try_send(work).is_ok()
        };
        if !queued {
            return available();
        }
        result.await.unwrap_or_else(|_| available())
    }
}

fn run_worker(script: Vec<u8>, mut requests: mpsc::Receiver<Work>) -> rquickjs::Result<()> {
    let runtime = Runtime::new()?;
    runtime.set_memory_limit(192 * 1024 * 1024);
    runtime.set_max_stack_size(768 * 1024);
    let deadline = Arc::new(Mutex::new(Instant::now() + Duration::from_secs(5)));
    let interrupt = deadline.clone();
    runtime.set_interrupt_handler(Some(Box::new(move || {
        Instant::now() >= *interrupt.lock().unwrap()
    })));
    let context = Context::full(&runtime)?;
    context.with(|ctx| {
        let globals = ctx.globals();
        globals.set(
            "__privacyNonce",
            Func::from(|length: usize| {
                let length = length.min(32);
                let bytes = ring::rand::generate::<[u8; 32]>(&ring::rand::SystemRandom::new())
                    .map_err(|_| rquickjs::Error::Unknown)?
                    .expose();
                Ok::<_, rquickjs::Error>(
                    bytes[..length]
                        .iter()
                        .map(|byte| format!("{byte:02x}"))
                        .collect::<String>(),
                )
            }),
        )?;
        globals.set(
            "__privacyByteLength",
            Func::from(|value: String| value.len()),
        )?;
        globals.set(
            "__privacyIpVersion",
            Func::from(|value: String| match value.parse::<IpAddr>() {
                Ok(IpAddr::V4(_)) => 4,
                Ok(IpAddr::V6(_)) => 6,
                Err(_) => 0,
            }),
        )?;
        globals.set(
            "__privacyInRanges",
            Func::from(|value: String, ranges: String| {
                let Ok(address) = value.parse::<IpAddr>() else {
                    return false;
                };
                serde_json::from_str::<Vec<String>>(&ranges).is_ok_and(|networks| {
                    networks.iter().any(|network| {
                        network
                            .parse::<ipnet::IpNet>()
                            .is_ok_and(|network| network.contains(&address))
                    })
                })
            }),
        )?;
        ctx.eval::<(), _>(script)
    })?;

    while let Some((operation, payload, response)) = requests.blocking_recv() {
        if response.is_closed() {
            continue;
        }
        *deadline.lock().unwrap() = Instant::now() + Duration::from_secs(5);
        let output = context.with(|ctx| {
            let request: Function = ctx.globals().get("NetcattyPrivacy")?;
            let result = request.call::<_, String>((operation.as_str(), payload.as_str()));
            if let Err(rquickjs::Error::Exception) = &result {
                let _ = ctx.catch();
            }
            result
        });
        let value = output
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_else(
                || json!({"ok": false, "error": "AI privacy could not safely process this value"}),
            );
        let _ = response.send(value);
    }
    Ok(())
}

#[tauri::command]
pub async fn ai_privacy(window: WebviewWindow, operation: String, payload: Value) -> Value {
    let permitted = matches!(window.label(), "main" | "settings")
        || window.label().starts_with("session-window-");
    if !permitted
        || (operation == "syncNoteGrants" && !matches!(window.label(), "main" | "settings"))
        || matches!(
            operation.as_str(),
            "configure" | "normalizeExternal" | "redactExternal" | "restoreExternal" | "vaultNoteGrant"
        )
        || window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()
            .is_err()
    {
        return json!({"ok": false, "error": "Unauthorized"});
    }
    #[cfg(any(windows, target_os = "macos"))]
    let retiring_chat = (operation == "clear")
        .then(|| payload.as_str().map(str::to_owned))
        .flatten();
    let output = window
        .state::<AiPrivacy>()
        .request(operation, payload)
        .await;
    if window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_err()
    {
        return json!({"ok": false, "error": "Unauthorized"});
    }
    #[cfg(any(windows, target_os = "macos"))]
    if output["ok"] == true
        && let Some(chat) = retiring_chat
    {
        window
            .state::<crate::ai_capabilities::ChatScopes>()
            .clear_chat(window.label(), &chat);
        window
            .state::<crate::ai_capabilities::commands::Commands>()
            .clear_chat(window.label(), &chat);
    }
    output
}
