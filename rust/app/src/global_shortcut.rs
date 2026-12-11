use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Manager, WebviewWindow, Wry};
use tauri_plugin_global_shortcut::{GlobalShortcut, Shortcut, ShortcutState};

#[derive(Default)]
pub struct WindowShortcut(Mutex<Option<Registered>>);

struct Registered {
    name: String,
    shortcut: Shortcut,
}

pub fn initialize(app: &AppHandle) {
    let plugin = tauri_plugin_global_shortcut::Builder::new()
        .with_handler(|app, _, event| {
            if event.state() == ShortcutState::Pressed {
                let handle = app.clone();
                let _ = app.run_on_main_thread(move || {
                    if let Err(error) = crate::desktop_tray::toggle_main(&handle) {
                        eprintln!("Could not toggle the main window: {error}");
                    }
                });
            }
        })
        .build();
    if let Err(error) = app.plugin(plugin) {
        eprintln!("Global shortcuts are unavailable: {error}");
    }
}

fn accelerator(raw: &str) -> String {
    raw.split('+')
        .map(|part| match part.trim() {
            "⌘" | "Cmd" | "Command" => "CommandOrControl",
            "⌃" | "Ctrl" | "Control" => "Control",
            "⌥" | "Alt" | "Option" => "Alt",
            "Win" | "Super" | "Meta" => "Super",
            "↑" => "Up",
            "↓" => "Down",
            "←" => "Left",
            "→" => "Right",
            "↵" | "Enter" | "Return" => "Return",
            "⇥" | "Tab" => "Tab",
            "⌫" | "Backspace" => "Backspace",
            "Del" => "Delete",
            "Esc" => "Escape",
            "~" => "`",
            part => part,
        })
        .collect::<Vec<_>>()
        .join("+")
}

fn parse_accelerator(display: &str) -> Result<Shortcut, String> {
    let native = display
        .split('+')
        .map(|part| if part == "Return" { "Enter" } else { part })
        .collect::<Vec<_>>()
        .join("+");
    native.parse().map_err(|_| "Invalid hotkey format".into())
}

#[derive(Serialize)]
pub struct Registration {
    success: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    accelerator: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

fn replace(app: &AppHandle, name: Option<String>) -> Result<Option<String>, String> {
    let shortcuts = app.try_state::<GlobalShortcut<Wry>>();
    let state = app.state::<WindowShortcut>();
    // Serialize replacement and cleanup while native calls run on the main thread.
    let mut current = state.0.lock().map_err(|error| error.to_string())?;
    if let Some(existing) = current.as_ref()
        && let Some(shortcuts) = &shortcuts
    {
        shortcuts
            .unregister(existing.shortcut)
            .map_err(|error| error.to_string())?;
    }
    *current = None;
    let Some(name) = name.filter(|name| !matches!(name.as_str(), "" | "Disabled")) else {
        return Ok(None);
    };
    let parsed = accelerator(&name);
    let shortcut = parse_accelerator(&parsed)?;
    let shortcuts = shortcuts.ok_or("Global shortcuts are unavailable in this desktop session")?;
    if app.get_webview_window("main").is_none() {
        return Err("The main window is unavailable".into());
    }
    shortcuts.register(shortcut).map_err(|error| match error {
        tauri_plugin_global_shortcut::Error::GlobalHotkey(message)
            if message.starts_with("HotKey already registered:") =>
        {
            "Hotkey may be in use by another application".to_owned()
        }
        error => error.to_string(),
    })?;
    *current = Some(Registered { name, shortcut });
    Ok(Some(parsed))
}

pub fn remove_after_main_close(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        if let Err(error) = replace(&app, None) {
            eprintln!("Could not unregister the global window shortcut: {error}");
        }
    });
}

#[tauri::command]
pub async fn register_window_shortcut(
    window: WebviewWindow,
    hotkey: Option<String>,
) -> Result<Registration, String> {
    ensure_settings_window(&window)?;
    let unregister = hotkey.is_none();
    tauri::async_runtime::spawn_blocking(move || {
        Ok(match replace(window.app_handle(), hotkey) {
            Ok(accelerator) => Registration {
                success: true,
                enabled: (!unregister).then_some(accelerator.is_some()),
                accelerator,
                error: None,
            },
            Err(error) => Registration {
                success: false,
                enabled: None,
                accelerator: None,
                error: Some(error),
            },
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

#[derive(Serialize)]
pub struct ShortcutStatus {
    enabled: bool,
    hotkey: Option<String>,
}

#[tauri::command]
pub async fn window_shortcut_status(window: WebviewWindow) -> Result<ShortcutStatus, String> {
    ensure_settings_window(&window)?;
    tauri::async_runtime::spawn_blocking(move || {
        let state = window.state::<WindowShortcut>();
        let current = state.0.lock().map_err(|error| error.to_string())?;
        Ok(ShortcutStatus {
            enabled: current.is_some(),
            hotkey: current.as_ref().map(|entry| entry.name.clone()),
        })
    })
    .await
    .map_err(|error| error.to_string())?
}

fn ensure_settings_window(window: &WebviewWindow) -> Result<(), String> {
    if matches!(window.label(), "main" | "settings") {
        Ok(())
    } else {
        Err("This window cannot change the global window shortcut".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tauri_plugin_global_shortcut::{Code, Modifiers};

    #[test]
    fn accepts_original_recorded_symbols_and_default_shortcut() {
        for (input, expected, modifiers, code) in [
            ("Ctrl + `", "Control+`", Modifiers::CONTROL, Code::Backquote),
            ("⌃ + `", "Control+`", Modifiers::CONTROL, Code::Backquote),
            ("⌥ + ↑", "Alt+Up", Modifiers::ALT, Code::ArrowUp),
            (
                "Meta + Shift + ↵",
                "Super+Shift+Return",
                Modifiers::SUPER | Modifiers::SHIFT,
                Code::Enter,
            ),
            (
                "Control + F12",
                "Control+F12",
                Modifiers::CONTROL,
                Code::F12,
            ),
        ] {
            let converted = accelerator(input);
            assert_eq!(converted, expected);
            assert_eq!(
                parse_accelerator(&converted).unwrap(),
                Shortcut::new(Some(modifiers), code)
            );
        }
        assert!(parse_accelerator(&accelerator("Ctrl + Shift")).is_err());
    }
}
