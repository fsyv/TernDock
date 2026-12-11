use std::collections::VecDeque;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

use crate::app_lock::AppLock;

mod arguments;
mod registry;

use arguments::{Intent, Kind};
use registry::Registration;

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Preference {
    Ssh,
    Jms,
    Explorer,
}

impl Preference {
    fn file(self) -> &'static str {
        match self {
            Self::Ssh => "ssh-deep-link-preferences.json",
            Self::Jms => "jms-deep-link-preferences.json",
            Self::Explorer => "explorer-context-menu-preferences.json",
        }
    }

    fn excludes(self, intent: &Intent) -> bool {
        if intent.via_command_line {
            return false;
        }
        matches!(
            (self, intent.kind),
            (Self::Ssh, Kind::Ssh | Kind::Telnet) | (Self::Jms, Kind::Jms)
        )
    }
}

#[derive(Deserialize, Serialize)]
struct SavedPreference {
    enabled: bool,
}

struct State {
    ssh: bool,
    jms: bool,
    explorer: bool,
    renderer_ready: bool,
    startup_settled: bool,
    pending: VecDeque<Intent>,
}

impl State {
    fn enabled(&self, kind: Preference) -> bool {
        match kind {
            Preference::Ssh => self.ssh,
            Preference::Jms => self.jms,
            Preference::Explorer => self.explorer,
        }
    }

    fn set(&mut self, kind: Preference, enabled: bool) {
        match kind {
            Preference::Ssh => self.ssh = enabled,
            Preference::Jms => self.jms = enabled,
            Preference::Explorer => self.explorer = enabled,
        }
        if !enabled {
            self.pending.retain(|intent| !kind.excludes(intent));
        }
    }
}

pub(crate) struct LaunchIntents {
    data_dir: PathBuf,
    registration: Registration,
    state: Mutex<State>,
}

impl LaunchIntents {
    pub(crate) fn load(app: &AppHandle) -> Result<Self, Box<dyn std::error::Error>> {
        let data_dir = app.path().app_data_dir()?;
        let registration =
            Registration::new(app.config().identifier.clone(), std::env::current_exe()?);
        let configure = |kind: Preference, default| {
            let enabled = read_preference(&data_dir, kind).unwrap_or(default);
            // On existing installations a different app can already own the
            // URL or Explorer command. Keep receiving explicit argv links.
            if let Err(error) = registration.apply(kind, enabled)
                && error.kind() != io::ErrorKind::AlreadyExists
            {
                eprintln!("Could not apply a TernDock launch preference: {error}");
            }
            enabled
        };
        let ssh = configure(Preference::Ssh, true);
        let jms = configure(Preference::Jms, false);
        let explorer = configure(
            Preference::Explorer,
            registration.enabled(Preference::Explorer),
        );
        let argv: Vec<_> = std::env::args_os()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect();
        let cwd = std::env::current_dir()?;
        let pending = arguments::collect(&argv, &cwd, ssh, jms, false).into();
        Ok(Self {
            data_dir,
            registration,
            state: Mutex::new(State {
                ssh,
                jms,
                explorer,
                renderer_ready: false,
                startup_settled: false,
                pending,
            }),
        })
    }

    fn flush(&self, app: &AppHandle) {
        if app.state::<AppLock>().require_unlocked().is_err() {
            return;
        }
        let mut state = self.state.lock().unwrap();
        if !state.renderer_ready || app.get_webview_window("main").is_none() {
            return;
        }
        while let Some(intent) = state.pending.front() {
            if app
                .emit_to("main", "netcatty:launch-intent", intent)
                .is_err()
            {
                return;
            }
            state.pending.pop_front();
        }
        if !state.startup_settled
            && app
                .emit_to("main", "netcatty:startup:coldStartIntentsSettled", ())
                .is_ok()
        {
            state.startup_settled = true;
        }
    }
}

#[tauri::command]
pub(crate) fn launch_preferences(
    window: WebviewWindow,
    kind: Preference,
    enabled: Option<bool>,
) -> Result<Value, String> {
    if !matches!(window.label(), "main" | "settings") {
        return Err("This window cannot manage launch preferences".into());
    }
    let launch = window.state::<LaunchIntents>();
    if enabled.is_some() {
        window.state::<AppLock>().require_unlocked()?;
    }
    let mut state = launch.state.lock().unwrap();
    let current = state.enabled(kind);
    let Some(enabled) = enabled else {
        return Ok(match kind {
            Preference::Explorer => json!({ "enabled": current, "supported": true }),
            _ => json!(current),
        });
    };
    let mut next = current;
    let success = match launch.registration.apply(kind, enabled) {
        Ok(()) => match write_preference(&launch.data_dir, kind, enabled) {
            Ok(()) => {
                next = enabled;
                true
            }
            Err(error) => {
                if launch.registration.apply(kind, current).is_err() {
                    next = enabled;
                }
                eprintln!("Could not save a TernDock launch preference: {error}");
                false
            }
        },
        Err(error) => {
            if error.kind() != io::ErrorKind::AlreadyExists {
                eprintln!("Could not update a TernDock launch preference: {error}");
            }
            false
        }
    };
    state.set(kind, next);
    Ok(match kind {
        Preference::Explorer => json!({ "enabled": next, "supported": true, "success": success }),
        _ => json!({ "enabled": next, "success": success }),
    })
}

pub(crate) fn receive_secondary(app: &AppHandle, argv: &[String], cwd: &str) {
    let Some(launch) = app.try_state::<LaunchIntents>() else {
        return;
    };
    {
        let mut state = launch.state.lock().unwrap();
        let pending = arguments::collect(argv, Path::new(cwd), state.ssh, state.jms, true);
        if pending.is_empty() {
            return;
        }
        state.pending.extend(pending);
    }
    launch.flush(app);
}

pub(crate) fn renderer_ready(window: &WebviewWindow) {
    if window.label() != "main" || window.state::<AppLock>().require_unlocked().is_err() {
        return;
    }
    let app = window.app_handle();
    let launch = app.state::<LaunchIntents>();
    let has_pending = {
        let mut state = launch.state.lock().unwrap();
        state.renderer_ready = true;
        !state.pending.is_empty()
    };
    if has_pending {
        let _ = crate::desktop_tray::reveal_main(app);
    }
    launch.flush(app);
}

pub(crate) fn resume_after_unlock(app: &AppHandle) {
    // Some App Lock callers publish their runtime event while holding its
    // mutex. Defer until that caller can release the lock.
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        if let Some(launch) = app.try_state::<LaunchIntents>() {
            launch.flush(&app);
        }
    });
}

pub(crate) fn renderer_destroyed(app: &AppHandle) {
    if let Some(launch) = app.try_state::<LaunchIntents>() {
        let mut state = launch.state.lock().unwrap();
        state.renderer_ready = false;
        state.startup_settled = false;
    }
}

fn read_preference(data_dir: &Path, kind: Preference) -> Option<bool> {
    let saved = fs::read(data_dir.join(kind.file())).ok()?;
    let preference = serde_json::from_slice::<SavedPreference>(&saved).ok()?;
    Some(preference.enabled)
}

fn write_preference(data_dir: &Path, kind: Preference, enabled: bool) -> io::Result<()> {
    fs::create_dir_all(data_dir)?;
    let mut staged = tempfile::NamedTempFile::new_in(data_dir)?;
    serde_json::to_writer(&mut staged, &SavedPreference { enabled })?;
    staged.as_file().sync_all()?;
    staged.persist(data_dir.join(kind.file()))?;
    Ok(())
}
