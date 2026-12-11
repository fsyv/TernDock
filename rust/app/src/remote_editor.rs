pub(crate) mod bridge;
mod config_text;
mod path;
pub(crate) mod proxy;

use std::env;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde_json::{Map, Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{app_lock::AppLock, shell};

use self::path::encode_remote_ssh_path;

const DETACHED_PROCESS: u32 = 0x0000_0008;
const EDITORS: [(&str, &str, &str); 4] = [
    ("zed", "Zed", "zed.exe"),
    ("vscode", "Microsoft VS Code", "Code.exe"),
    ("cursor", "cursor", "Cursor.exe"),
    ("windsurf", "Windsurf", "Windsurf.exe"),
];

fn detect_editor(id: &str) -> Option<PathBuf> {
    let (_, parent, file) = EDITORS.iter().find(|(editor, ..)| *editor == id)?;
    if let Some(file) = shell::executable(file) {
        return Some(file);
    }
    let local_data = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| dirs::home_dir().unwrap_or_default().join("AppData/Local"));
    let program_files = env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
    let local_program = local_data.join("Programs").join(parent);
    let mut candidates = Vec::new();
    if id == "zed" {
        candidates.push(local_program.join("bin/zed.exe"));
        candidates.push(local_program.join("Zed.exe"));
        candidates.push(local_data.join("Zed/Zed.exe"));
        candidates.push(program_files.join(parent).join("Zed.exe"));
    } else {
        candidates.push(local_program.join(file));
        candidates.push(program_files.join(parent).join(file));
    }
    candidates.into_iter().find(|path| path.is_file())
}

#[tauri::command]
pub async fn detect_remote_editors(window: WebviewWindow) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let editors = tokio::task::spawn_blocking(|| {
        EDITORS
            .iter()
            .map(|(id, ..)| {
                let path = detect_editor(id);
                (
                    (*id).to_owned(),
                    json!({ "id": id, "detectedPath": path, "available": path.is_some() }),
                )
            })
            .collect::<Map<String, Value>>()
    })
    .await
    .map_err(|error| error.to_string())?;
    window.state::<AppLock>().require_unlocked()?;
    Ok(Value::Object(editors))
}

fn remote_path(input: &Value) -> Result<&str, String> {
    let path = input.as_str().ok_or("Remote path must be a string")?;
    if path.is_empty() {
        return Err("Remote path is empty".into());
    }
    if path.encode_utf16().count() > 2048 {
        return Err("Remote path is too long".into());
    }
    if path.bytes().any(|byte| byte.is_ascii_control()) {
        return Err("Remote path contains invalid control characters".into());
    }
    if !path.starts_with('/') && path != "~" && !path.starts_with("~/") {
        return Err("Remote path must be absolute".into());
    }
    Ok(path)
}

fn direct_target(input: &Value) -> Result<&str, String> {
    let target = input
        .as_str()
        .map(str::trim)
        .filter(|target| !target.is_empty())
        .ok_or("SSH target is empty")?;
    if target.encode_utf16().count() > 512
        || target.starts_with('-')
        || target
            .chars()
            .any(|ch| ch.is_whitespace() || "/\\'\"`$;|&<>\0".contains(ch))
    {
        return Err("SSH target contains invalid characters".into());
    }
    Ok(target)
}

fn has_argument_control(value: &str) -> bool {
    value.contains(['\r', '\n', '\0'])
}

fn native_executable(path: &Path) -> Result<PathBuf, String> {
    const BATCH_ERROR: &str = "Windows batch launchers (.cmd/.bat) are not supported for remote editor launches. Configure the native .exe executable instead.";
    let is_batch = |path: &Path| {
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
    };
    if is_batch(path) {
        return Err(BATCH_ERROR.into());
    }
    let resolved = if path.components().count() == 1 {
        path.to_str()
            .and_then(shell::executable)
            .unwrap_or_else(|| path.to_owned())
    } else {
        path.to_owned()
    };
    let resolved = resolved.canonicalize().map_err(|error| error.to_string())?;
    if is_batch(&resolved) {
        return Err(BATCH_ERROR.into());
    }
    Ok(resolved)
}

fn launch_args(
    editor: &str,
    kind: &str,
    target: &str,
    path: &str,
    custom: &Value,
) -> (Vec<String>, String) {
    static PLACEHOLDER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\{(sshUri|sshTarget|remotePath|encodedPath|kind)\}")
            .expect("remote editor argument placeholders")
    });
    let encoded = encode_remote_ssh_path(path);
    let ssh_uri = format!("ssh://{target}{encoded}");
    match editor {
        "zed" => (vec![ssh_uri.clone()], ssh_uri),
        "custom" => {
            let args: Vec<String> = custom
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|item| !item.is_empty() && !has_argument_control(item))
                .take(32)
                .map(|item| {
                    PLACEHOLDER
                        .replace_all(item, |capture: &Captures<'_>| {
                            match &capture[1] {
                                "sshUri" => ssh_uri.as_str(),
                                "sshTarget" => target,
                                "remotePath" => path,
                                "encodedPath" => &encoded,
                                _ => kind,
                            }
                            .to_owned()
                        })
                        .into_owned()
                })
                .collect();
            (
                if args.is_empty() {
                    vec![ssh_uri.clone()]
                } else {
                    args
                },
                ssh_uri,
            )
        }
        _ => {
            let uri = format!("vscode-remote://ssh-remote+{target}{encoded}");
            let option = if kind == "file" {
                "--file-uri"
            } else {
                "--folder-uri"
            };
            (vec![option.into(), uri.clone()], uri)
        }
    }
}

#[tauri::command]
pub async fn open_remote_editor(window: WebviewWindow, payload: Value) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    tokio::task::spawn_blocking(move || {
        let editor = payload["editorId"].as_str().unwrap_or("zed");
        if editor != "custom" && !EDITORS.iter().any(|(id, ..)| *id == editor) {
            return Err(format!("Unsupported external editor: {editor}"));
        }
        let path = remote_path(&payload["remotePath"])?;
        let kind = match payload["kind"].as_str() {
            Some("file") => "file",
            Some("dir") => "dir",
            _ => "auto",
        };
        let configured = payload["executablePath"]
            .as_str()
            .unwrap_or_default()
            .trim();
        let executable = if configured.is_empty() {
            detect_editor(editor).ok_or_else(|| {
                format!("Could not find executable for {editor}. Configure its path in Settings.")
            })?
        } else {
            PathBuf::from(configured)
        };
        if has_argument_control(configured) {
            return Err("Executable path contains invalid characters".into());
        }
        let executable = native_executable(&executable)?;
        let (mode, target) = if payload["connectionMode"].as_str() == Some("direct") {
            (
                "direct",
                direct_target(&payload["directSshTarget"])?.to_owned(),
            )
        } else {
            (
                "bridge",
                window
                    .state::<bridge::Bridge>()
                    .register(&window, &payload)?,
            )
        };
        let (args, uri) = launch_args(editor, kind, &target, path, &payload["customArgs"]);
        window.state::<AppLock>().require_unlocked()?;
        Command::new(executable)
            .args(args)
            .creation_flags(DETACHED_PROCESS)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| error.to_string())?;
        Ok(json!({
            "ok": true,
            "editorId": editor,
            "sshTarget": target,
            "remotePath": path,
            "displayUri": uri,
            "connectionMode": mode,
        }))
    })
    .await
    .map_err(|error| error.to_string())?
}
