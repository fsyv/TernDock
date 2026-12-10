use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::app_lock::AppLock;
use crate::dialogs::{self, Filter, Options};

#[tauri::command]
pub async fn select_application(window: WebviewWindow) -> Result<Value, String> {
    let (directory, filters) = if cfg!(target_os = "macos") {
        (
            PathBuf::from("/Applications"),
            vec![Filter::new("Applications", &["app"])],
        )
    } else if cfg!(windows) {
        let directory = std::env::var_os("ProgramFiles")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\Program Files"));
        (
            directory,
            vec![Filter::new("Executables", &["exe", "com", "bat", "cmd"])],
        )
    } else {
        (PathBuf::from("/usr/bin"), Vec::new())
    };
    let choice = dialogs::select_path(
        window,
        Options::open_file("Select Application", directory, filters),
    )
    .await?;
    Ok(choice.map_or(Value::Null, |path| {
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        json!({ "path": path, "name": name })
    }))
}

#[tauri::command]
pub async fn open_file(
    window: WebviewWindow,
    path: PathBuf,
    application: Option<PathBuf>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        open(&path, application.as_deref()).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn open_path(window: WebviewWindow, path: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<AppLock>().require_unlocked()?;
        if path.trim().is_empty() {
            return Err("Invalid path".into());
        }
        let path = std::path::absolute(path).map_err(|error| error.to_string())?;
        open_default(&path).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) fn open_default(path: &Path) -> io::Result<()> {
    std::fs::metadata(path)?;
    open::that_detached(path)
}

fn open(path: &Path, application: Option<&Path>) -> io::Result<()> {
    if !path.is_absolute() || !std::fs::metadata(path)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid file path",
        ));
    }
    if let Some(application) = application
        && (!application.is_absolute() || !application.exists())
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid application path",
        ));
    }

    let Some(application) = application else {
        return open_default(path);
    };
    let mut command = if cfg!(target_os = "macos") {
        let mut command = Command::new("open");
        command.arg("-a").arg(application);
        command
    } else {
        Command::new(application)
    };
    let mut child = command
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    if cfg!(target_os = "macos") {
        if !child.wait()?.success() {
            return Err(io::Error::other("Could not open the file"));
        }
    } else if !cfg!(windows) {
        tauri::async_runtime::spawn_blocking(move || {
            let _ = child.wait();
        });
    }
    Ok(())
}
