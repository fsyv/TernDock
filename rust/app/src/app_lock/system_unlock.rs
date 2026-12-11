use std::num::NonZeroUsize;
use std::sync::{Mutex, MutexGuard};

use netcatty_windows_credentials::hello;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::sync::watch;

use super::{AppLock, LockInput, SETTINGS_EVENT, Settings, State, publish, set_locked};

type UnlockResult = Result<Value, String>;

#[derive(Default)]
pub(super) struct Requests(Mutex<Option<watch::Receiver<Option<UnlockResult>>>>);

pub(super) async fn share_unlock(window: WebviewWindow) -> UnlockResult {
    let mut result = {
        let lock = window.state::<AppLock>();
        let mut active = lock
            .system_unlock
            .0
            .lock()
            .map_err(|error| error.to_string())?;
        if let Some(result) = &*active {
            result.clone()
        } else {
            let (completed, result) = watch::channel(None);
            *active = Some(result.clone());
            let owner = window.clone();
            tauri::async_runtime::spawn_blocking(move || {
                let lock = owner.state::<AppLock>();
                let outcome = unlock(&owner, &lock);
                completed.send_replace(Some(outcome));
                if let Ok(mut active) = lock.system_unlock.0.lock() {
                    *active = None;
                }
            });
            result
        }
    };
    result
        .wait_for(Option::is_some)
        .await
        .map_err(|error| error.to_string())?
        .clone()
        .ok_or_else(|| "Missing Windows Hello response".to_owned())?
}

pub(super) fn handle(
    window: &WebviewWindow,
    lock: &AppLock,
    action: &str,
    input: LockInput,
) -> Result<Value, String> {
    match action {
        "system-status" => {
            let reason = hello::availability();
            let state = read_state(lock)?;
            let can_lock = can_lock(&state.settings);
            Ok(json!({
                "supported": true,
                "available": can_lock && reason == Some("Available"),
                "enabled": can_lock && state.settings.system_unlock_enabled,
                "platform": "win32",
                "label": "Windows Hello",
                "reason": reason,
            }))
        }
        "system-settings" => configure(window, lock, input),
        _ => Err("Unknown system unlock action".into()),
    }
}

fn read_state(lock: &AppLock) -> Result<MutexGuard<'_, State>, String> {
    lock.state.lock().map_err(|error| error.to_string())
}

fn can_lock(settings: &Settings) -> bool {
    settings.enabled && settings.password_verifier.is_some()
}

fn failure(error: &str) -> Value {
    json!({ "ok": false, "error": error })
}

fn window_handle(window: &WebviewWindow) -> Option<NonZeroUsize> {
    NonZeroUsize::new(window.hwnd().ok()?.0 as usize)
}

fn confirm(window: &WebviewWindow, lock: &AppLock) -> Result<(), &'static str> {
    let _prompt = lock.system_prompt.try_lock().map_err(|_| "unavailable")?;
    if hello::availability() != Some("Available") {
        return Err("unavailable");
    }
    let owner = window_handle(window).ok_or("unavailable")?;
    hello::verify(owner)?;
    if window_handle(window) != Some(owner) {
        return Err("unavailable");
    }
    Ok(())
}

fn configure(window: &WebviewWindow, lock: &AppLock, input: LockInput) -> Result<Value, String> {
    let mut state = read_state(lock)?;
    if !can_lock(&state.settings) {
        return Ok(failure("unavailable"));
    }
    if !input.enabled {
        if state.runtime.locked && input.current_password.is_empty() {
            return Ok(failure("locked"));
        }
        if !input.current_password.is_empty()
            && !state
                .settings
                .password_verifier
                .as_ref()
                .is_some_and(|verifier| verifier.matches(&input.current_password))
        {
            return Ok(failure("incorrect"));
        }
    } else if !state.settings.system_unlock_enabled {
        let verifier_at_prompt = state.settings.password_verifier.clone();
        drop(state);
        if let Err(error) = confirm(window, lock) {
            return Ok(failure(error));
        }
        state = read_state(lock)?;
        if !can_lock(&state.settings) || state.settings.password_verifier != verifier_at_prompt {
            return Ok(failure("unavailable"));
        }
    }

    let mut settings = state.settings.clone();
    settings.system_unlock_enabled = input.enabled;
    settings.system_unlock_auto_prompt_enabled = input.enabled && input.auto_prompt_enabled;
    lock.persist(&settings).map_err(|error| error.to_string())?;
    state.settings = settings;
    let public = state.settings.public();
    let _ = window.app_handle().emit(SETTINGS_EVENT, &public);
    Ok(json!(public))
}

fn unlock(window: &WebviewWindow, lock: &AppLock) -> Result<Value, String> {
    let version_at_prompt = {
        let state = read_state(lock)?;
        if !can_lock(&state.settings) {
            return Ok(failure("unavailable"));
        }
        if !state.settings.system_unlock_enabled {
            return Ok(failure("disabled"));
        }
        if !state.runtime.locked {
            return Ok(failure("not-locked"));
        }
        state.runtime.version
    };
    if let Err(error) = confirm(window, lock) {
        return Ok(failure(error));
    }
    let mut state = read_state(lock)?;
    if !can_lock(&state.settings) || !state.settings.system_unlock_enabled {
        return Ok(failure("disabled"));
    }
    if !state.runtime.locked || state.runtime.version != version_at_prompt {
        return Ok(failure("not-locked"));
    }
    state.unlock_failures = 0;
    state.next_attempt = 0;
    set_locked(&mut state.runtime, None);
    publish(window.app_handle(), &state.runtime);
    Ok(json!({ "ok": true }))
}
