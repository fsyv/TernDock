use std::{
    fs::{self, OpenOptions},
    io::{self, Write},
};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::{app_lock::AppLock, temp_dirs::TempDirs};

const FILE: &str = "netcatty-ssh.log";

fn enabled() -> bool {
    std::env::var("NETCATTY_SSH_DEBUG").is_ok_and(|value| value == "1")
}

pub(super) fn connection_event(window: &WebviewWindow, options: &super::SshOptions, event: &str) {
    if !enabled()
        && options
            .extra
            .get("sshDebugLogEnabled")
            .and_then(Value::as_bool)
            != Some(true)
    {
        return;
    }
    let time = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    let detail = json!({ "sessionId": options.session_id, "hostname": options.hostname });
    let line = format!("[{time}] {event} {detail}\n");
    let _ = window.state::<TempDirs>().with_directory(|directory| {
        let path = directory.join(FILE);
        if let Ok(meta) = fs::symlink_metadata(&path)
            && (!meta.is_file() || crate::temp_dirs::linked(&meta))
        {
            return Err(io::Error::other("Invalid SSH log file"));
        }
        OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?
            .write_all(line.as_bytes())
    });
}

#[tauri::command]
pub(crate) fn ssh_debug_log_info(window: WebviewWindow) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    window.state::<TempDirs>().with_directory(|directory| {
        let path = directory.join(FILE);
        let meta = fs::symlink_metadata(&path).ok().filter(|info| info.is_file() && !crate::temp_dirs::linked(info));
        Ok(json!({ "enabled": enabled(), "path": path, "exists": meta.is_some(), "size": meta.map_or(0, |info| info.len()) }))
    }).map_err(super::message)
}

#[tauri::command]
pub(crate) fn open_ssh_debug_log_dir(window: WebviewWindow) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let result = window
        .state::<TempDirs>()
        .with_directory(crate::open_file::open_default);
    Ok(match result {
        Ok(()) => json!({ "success": true }),
        Err(error) => json!({ "success": false, "error": error.to_string() }),
    })
}
