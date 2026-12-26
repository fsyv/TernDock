use std::io::Write;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::pbkdf2::{PBKDF2_HMAC_SHA256, derive, verify};
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

#[cfg(windows)]
mod system_unlock;

const SETTINGS_EVENT: &str = "netcatty:appLock:settingsChanged";
const RUNTIME_EVENT: &str = "netcatty:appLock:runtimeStateChanged";
const ALGORITHM: &str = "PBKDF2-SHA256";

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verifier {
    version: u8,
    algorithm: String,
    iterations: NonZeroU32,
    salt: String,
    hash: String,
}

impl Verifier {
    fn new(password: &str) -> Result<Self, String> {
        let iterations = NonZeroU32::new(210_000).ok_or("Invalid hash iteration count")?;
        let mut salt = [0; 16];
        let mut hash = [0; 32];
        SystemRandom::new()
            .fill(&mut salt)
            .map_err(|_| "Could not generate password salt".to_owned())?;
        derive(
            PBKDF2_HMAC_SHA256,
            iterations,
            &salt,
            password.as_bytes(),
            &mut hash,
        );
        Ok(Self {
            version: 1,
            algorithm: ALGORITHM.into(),
            iterations,
            salt: STANDARD.encode(salt),
            hash: STANDARD.encode(hash),
        })
    }

    fn matches(&self, password: &str) -> bool {
        let (Ok(salt), Ok(hash)) = (STANDARD.decode(&self.salt), STANDARD.decode(&self.hash))
        else {
            return false;
        };
        self.version == 1
            && self.algorithm == ALGORITHM
            && self.iterations.get() >= 100_000
            && salt.len() == 16
            && hash.len() == 32
            && verify(
                PBKDF2_HMAC_SHA256,
                self.iterations,
                &salt,
                password.as_bytes(),
                &hash,
            )
            .is_ok()
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct Settings {
    enabled: bool,
    timeout_minutes: u8,
    password_verifier: Option<Verifier>,
    system_unlock_enabled: bool,
    system_unlock_auto_prompt_enabled: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            timeout_minutes: 15,
            password_verifier: None,
            system_unlock_enabled: false,
            system_unlock_auto_prompt_enabled: false,
        }
    }
}

impl Settings {
    fn public(&self) -> Self {
        let mut settings = self.clone();
        if let Some(verifier) = &mut settings.password_verifier {
            verifier.salt = STANDARD.encode([0; 16]);
            verifier.hash = STANDARD.encode([0; 32]);
        }
        settings
    }
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Runtime {
    initialized: bool,
    locked: bool,
    reason: Option<&'static str>,
    version: u64,
    last_locked_at: Option<u64>,
    last_unlocked_at: Option<u64>,
    last_activity_at: u64,
}

struct State {
    settings: Settings,
    runtime: Runtime,
    unlock_failures: u32,
    next_attempt: u64,
}

pub struct AppLock {
    path: PathBuf,
    state: Mutex<State>,
    #[cfg(windows)]
    system_prompt: Mutex<()>,
    #[cfg(windows)]
    system_unlock: system_unlock::Requests,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

impl AppLock {
    pub fn load(path: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        let mut settings: Settings = match std::fs::read(&path) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Settings::default(),
            Err(error) => return Err(error.into()),
        };
        let timestamp = now();
        let locked = settings.enabled;
        if locked && settings.password_verifier.is_none() {
            return Err("Invalid enabled App Lock settings".into());
        }
        settings.system_unlock_enabled &= settings.enabled;
        settings.system_unlock_auto_prompt_enabled &= settings.system_unlock_enabled;
        Ok(Self {
            state: Mutex::new(State {
                settings,
                runtime: Runtime {
                    initialized: true,
                    locked,
                    reason: locked.then_some("startup"),
                    version: 1,
                    last_locked_at: locked.then_some(timestamp),
                    last_unlocked_at: (!locked).then_some(timestamp),
                    last_activity_at: timestamp,
                },
                unlock_failures: 0,
                next_attempt: 0,
            }),
            path,
            #[cfg(windows)]
            system_prompt: Mutex::new(()),
            #[cfg(windows)]
            system_unlock: system_unlock::Requests::default(),
        })
    }

    pub fn require_unlocked(&self) -> Result<(), String> {
        self.with_unlocked(|| Ok(()))
    }

    // Pair checking the lock with registering the process to be stopped.
    // Always take this mutex before a plugin process registry, as lock() does.
    pub(crate) fn with_unlocked<T>(
        &self,
        action: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let state = self.state.lock().map_err(|error| error.to_string())?;
        if state.runtime.locked {
            return Err("TernDock is locked".into());
        }
        action()
    }

    fn persist(&self, settings: &Settings) -> Result<(), Box<dyn std::error::Error>> {
        let parent = self
            .path
            .parent()
            .ok_or("Missing App Lock data directory")?;
        std::fs::create_dir_all(parent)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer_pretty(&mut file, settings)?;
        file.write_all(b"\n")?;
        file.as_file().sync_all()?;
        file.persist(&self.path)?;
        Ok(())
    }
}

fn publish(app: &AppHandle, runtime: &Runtime) {
    if runtime.locked {
        #[cfg(windows)]
        crate::plugin_guest::Plugins::lock(app);
        #[cfg(target_os = "macos")]
        crate::mac_native_plugins::stop_all(app);
        #[cfg(windows)]
        if let Some(logins) = app.try_state::<crate::ai_cli_discovery::codex_login::Logins>() {
            logins.cancel_all();
        }
        #[cfg(windows)]
        if let Some(turns) = app.try_state::<crate::ai_cli_discovery::turns::Turns>() {
            turns.cancel(None, None);
        }
        #[cfg(any(windows, target_os = "macos"))]
        if let Some(commands) = app.try_state::<crate::ai_capabilities::commands::Commands>() {
            commands.cancel_window(None);
        }
        #[cfg(windows)]
        if let Some(drags) = app.try_state::<crate::local_file_drag::LocalFileDrags>() {
            drags.cancel_all();
        }
        #[cfg(windows)]
        if let Some(prompts) = app.try_state::<crate::ssh::keygen::fido::Prompts>() {
            prompts.cancel_all();
        }
        app.state::<crate::ssh::monitor::Monitors>().stop_all();
        app.state::<crate::host_browser::panel::Panels>()
            .hide_locked();
    }
    for window in app.webview_windows().values() {
        let _ = window.set_content_protected(runtime.locked);
    }
    let _ = app.emit(RUNTIME_EVENT, runtime);
    crate::desktop_tray::lock_changed(app, runtime.locked);
    #[cfg(any(windows, target_os = "macos"))]
    if runtime.locked {
        crate::sunshine::shutdown(app);
    }
    #[cfg(windows)]
    if !runtime.locked {
        crate::deep_links::resume_after_unlock(app);
        crate::plugin_guest::Plugins::resume_after_unlock(app);
    }
}

pub fn lock_for_background(app: &AppHandle) {
    let lock = app.state::<AppLock>();
    let runtime = {
        let mut state = lock.state.lock().unwrap();
        if !state.settings.enabled || state.runtime.locked || state.settings.timeout_minutes == 0 {
            return;
        }
        set_locked(&mut state.runtime, Some("background"));
        state.runtime.clone()
    };
    publish(app, &runtime);
}

fn set_locked(runtime: &mut Runtime, reason: Option<&'static str>) {
    let timestamp = now();
    runtime.locked = reason.is_some();
    runtime.reason = reason;
    runtime.version = runtime.version.saturating_add(1);
    if runtime.locked {
        runtime.last_locked_at = Some(timestamp);
    } else {
        runtime.last_unlocked_at = Some(timestamp);
        runtime.last_activity_at = timestamp;
    }
}

pub fn synchronize(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(1)).await;
            let lock = app.state::<AppLock>();
            let snapshot = lock.state.lock().ok().and_then(|mut state| {
                let timeout = u64::from(state.settings.timeout_minutes) * 60_000;
                if !state.settings.enabled
                    || state.runtime.locked
                    || timeout == 0
                    || now().saturating_sub(state.runtime.last_activity_at) < timeout
                {
                    return None;
                }
                set_locked(&mut state.runtime, Some("idle"));
                Some(state.runtime.clone())
            });
            if let Some(runtime) = snapshot {
                publish(&app, &runtime);
            }
        }
    });
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct LockInput {
    current_password: String,
    next_password: String,
    timeout_minutes: Option<u8>,
    reason: Option<String>,
    #[cfg(windows)]
    enabled: bool,
    #[cfg(windows)]
    auto_prompt_enabled: bool,
}

#[tauri::command]
pub async fn app_lock(
    window: WebviewWindow,
    action: String,
    input: Option<LockInput>,
) -> Result<Value, String> {
    #[cfg(windows)]
    if action == "system-unlock" {
        return system_unlock::share_unlock(window).await;
    }
    tauri::async_runtime::spawn_blocking(move || {
        let app = window.app_handle();
        let lock = app.state::<AppLock>();
        let input = input.unwrap_or_default();
        if matches!(
            action.as_str(),
            "system-status" | "system-settings" | "system-unlock"
        ) {
            #[cfg(windows)]
            return system_unlock::handle(&window, &lock, &action, input);
            #[cfg(not(windows))]
            return Ok(if action == "system-status" {
                json!({ "supported": false, "available": false, "enabled": false,
                    "platform": "unsupported", "label": null, "reason": null })
            } else {
                json!({ "ok": false, "error": "unsupported" })
            });
        }
        let mut state = lock.state.lock().map_err(|error| error.to_string())?;
        match action.as_str() {
            "runtime" => return Ok(json!(state.runtime)),
            "settings" => return Ok(json!(state.settings.public())),
            "activity" => {
                if !state.runtime.locked {
                    state.runtime.last_activity_at = now();
                }
                return Ok(json!(state.runtime));
            }
            "lock" => {
                if state.settings.enabled {
                    let reason = match input.reason.as_deref() {
                        Some("startup") => "startup",
                        Some("idle") => "idle",
                        Some("background") => "background",
                        _ => "manual",
                    };
                    if reason != "background" || state.settings.timeout_minutes > 0 {
                        set_locked(&mut state.runtime, Some(reason));
                        publish(app, &state.runtime);
                    }
                }
                return Ok(json!(state.runtime));
            }
            "unlock" => {
                if !state.runtime.locked && !state.settings.enabled {
                    return Ok(json!({ "ok": true }));
                }
                if state.settings.enabled
                    && (!state.runtime.locked
                        || now() < state.next_attempt
                        || !state
                            .settings
                            .password_verifier
                            .as_ref()
                            .is_some_and(|verifier| verifier.matches(&input.current_password)))
                {
                    if state.runtime.locked && now() >= state.next_attempt {
                        state.unlock_failures = state.unlock_failures.saturating_add(1);
                        let delay = 250 << state.unlock_failures.saturating_sub(1).min(3);
                        state.next_attempt = now().saturating_add(delay);
                    }
                    return Ok(json!({ "ok": false, "error": "incorrect" }));
                }
                state.unlock_failures = 0;
                state.next_attempt = 0;
                set_locked(&mut state.runtime, None);
                publish(app, &state.runtime);
                return Ok(json!({ "ok": true }));
            }
            _ => {}
        }

        let mut settings = state.settings.clone();
        if matches!(action.as_str(), "password" | "disable" | "reset")
            && let Some(verifier) = &settings.password_verifier
        {
            if input.current_password.is_empty() {
                return Ok(json!({ "ok": false, "error": "empty-current" }));
            }
            if !verifier.matches(&input.current_password) {
                return Ok(json!({ "ok": false, "error": "incorrect" }));
            }
        }
        match action.as_str() {
            "enable" => settings.enabled = settings.password_verifier.is_some(),
            "disable" | "reset" => {
                settings.enabled = false;
                settings.password_verifier = None;
                settings.system_unlock_enabled = false;
                settings.system_unlock_auto_prompt_enabled = false;
            }
            "password" if input.next_password.is_empty() => {
                return Ok(json!({ "ok": false, "error": "empty-next" }));
            }
            "password" => {
                settings.enabled |= settings.password_verifier.is_none();
                settings.password_verifier = Some(Verifier::new(&input.next_password)?);
            }
            "timeout" => {
                settings.timeout_minutes = input
                    .timeout_minutes
                    .filter(|minutes| [0, 1, 5, 15, 30, 60].contains(minutes))
                    .unwrap_or(15);
            }
            _ => return Err("Unknown App Lock action".into()),
        }
        lock.persist(&settings).map_err(|error| error.to_string())?;
        if settings.enabled && !state.settings.enabled {
            state.runtime.last_activity_at = now();
        }
        state.settings = settings;
        if !state.settings.enabled && state.runtime.locked {
            set_locked(&mut state.runtime, None);
            publish(app, &state.runtime);
        }
        let public = state.settings.public();
        let _ = app.emit(SETTINGS_EVENT, &public);
        Ok(json!(public))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn process_registration_obeys_the_same_lock_as_session_shutdown() {
        let temp = tempfile::tempdir().unwrap();
        let lock = AppLock::load(temp.path().join("lock.json")).unwrap();
        set_locked(&mut lock.state.lock().unwrap().runtime, Some("background"));
        assert!(
            lock.with_unlocked::<()>(|| panic!("locked launch"))
                .is_err()
        );
        set_locked(&mut lock.state.lock().unwrap().runtime, None);
        lock.with_unlocked(|| {
            assert!(
                lock.state.try_lock().is_err(),
                "state must not change mid-registration"
            );
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn persisted_password_opens_locked_and_keeps_verifier_private() {
        let temp = tempfile::tempdir().expect("test profile");
        let path = temp.path().join("app-lock-settings.json");
        let original = AppLock::load(path.clone()).expect("new profile");
        assert!(original.require_unlocked().is_ok());

        let verifier = Verifier::new("界面锁密码").expect("test verifier");
        original
            .persist(&Settings {
                enabled: true,
                password_verifier: Some(verifier.clone()),
                ..Settings::default()
            })
            .expect("save settings");

        let reopened = AppLock::load(path).expect("reopen profile");
        assert!(reopened.require_unlocked().is_err());
        let stored = reopened.state.lock().expect("test lock");
        let public = stored.settings.public();
        let stored_verifier = stored
            .settings
            .password_verifier
            .as_ref()
            .expect("stored verifier");
        let public_verifier = public.password_verifier.expect("redacted verifier");
        assert_eq!(stored.runtime.reason, Some("startup"));
        assert!(stored_verifier.matches("界面锁密码"));
        assert!(!stored_verifier.matches("wrong"));
        assert_ne!(public_verifier.hash, verifier.hash);
        assert_eq!(public_verifier.hash, STANDARD.encode([0; 32]));
    }
}
