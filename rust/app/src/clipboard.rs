use std::{collections::HashSet, fs, io::Write, path::PathBuf};

use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Response};

#[cfg(windows)]
mod windows;

fn describe(paths: impl IntoIterator<Item = PathBuf>) -> Vec<Value> {
    let mut seen = HashSet::new();
    paths
        .into_iter()
        .filter_map(|path| {
            if !path.is_absolute() || !seen.insert(path.clone()) {
                return None;
            }
            let metadata = fs::metadata(&path).ok()?;
            if !metadata.is_file() && !metadata.is_dir() {
                return None;
            }
            Some(json!({
                "path": path,
                "name": path.file_name().unwrap_or_default().to_string_lossy(),
                "isDirectory": metadata.is_dir(),
                "size": if metadata.is_dir() { 0 } else { metadata.len() },
            }))
        })
        .collect()
}

#[cfg(not(windows))]
fn clipboard_files() -> Vec<Value> {
    let Ok(mut clipboard) = arboard::Clipboard::new() else {
        return Vec::new();
    };
    let files = describe(clipboard.get().file_list().unwrap_or_default());
    if !files.is_empty() {
        return files;
    }
    uri_files(&clipboard.get_text().unwrap_or_default())
}

#[cfg(windows)]
pub(crate) use windows::bootstrap_reader;

fn read_text() -> Result<String, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    match clipboard.get_text() {
        Ok(text) => Ok(text),
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) async fn text(value: Option<String>) -> Result<Option<String>, String> {
    if let Some(value) = value {
        return tauri::async_runtime::spawn_blocking(move || {
            arboard::Clipboard::new()
                .and_then(|mut clipboard| clipboard.set_text(value))
                .map(|_| None)
                .map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?;
    }
    #[cfg(windows)]
    let result = String::from_utf8(windows::read(windows::TEXT).await?)
        .map_err(|_| "Invalid clipboard text")?;
    #[cfg(not(windows))]
    let result = tauri::async_runtime::spawn_blocking(read_text)
        .await
        .map_err(|error| error.to_string())??;
    Ok(Some(result))
}

fn uri_files(text: &str) -> Vec<Value> {
    describe(
        text.lines()
            .map(str::trim)
            .filter(|line| line.starts_with("file://"))
            .filter_map(|line| url::Url::parse(line).ok()?.to_file_path().ok()),
    )
}

fn png(clipboard: &mut arboard::Clipboard) -> Option<Vec<u8>> {
    let raw = clipboard.get_image().ok()?;
    let width = u32::try_from(raw.width).ok()?;
    let height = u32::try_from(raw.height).ok()?;
    if width == 0
        || height == 0
        || raw.width.checked_mul(raw.height)?.checked_mul(4)? != raw.bytes.len()
    {
        return None;
    }
    let mut bytes = Vec::new();
    PngEncoder::new(&mut bytes)
        .write_image(&raw.bytes, width, height, ExtendedColorType::Rgba8)
        .ok()?;
    Some(bytes)
}

#[tauri::command]
pub async fn clipboard_data(window: WebviewWindow, operation: String) -> Result<Value, String> {
    #[cfg(windows)]
    if operation == "files" {
        let lock = window.state::<crate::app_lock::AppLock>();
        lock.require_unlocked()?;
        let files = windows::read(windows::FILES).await?;
        lock.require_unlocked()?;
        return serde_json::from_slice(&files).map_err(|_| "Invalid clipboard file list".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        window.state::<crate::app_lock::AppLock>().require_unlocked()?;
        match operation.as_str() {
            #[cfg(not(windows))]
            "files" => Ok(json!(clipboard_files())),
            "hasImage" => Ok(json!(arboard::Clipboard::new().ok().and_then(|mut clipboard| clipboard.get_image().ok())
                .is_some_and(|image| image.width > 0 && image.height > 0))),
            "image" => Ok(arboard::Clipboard::new().ok().and_then(|mut clipboard| {
                let bytes = png(&mut clipboard)?;
                let timestamp = chrono::Local::now().format("%Y%m%d-%H%M%S-%3f");
                let name = format!("netcatty-paste-{timestamp}.png");
                window.state::<crate::temp_dirs::TempDirs>().with_directory(|directory| {
                    let mut temp = tempfile::NamedTempFile::new_in(directory)?;
                    temp.write_all(&bytes)?;
                    let path = directory.join(&name);
                    temp.persist(&path)?;
                    Ok(json!({"path": path, "name": name, "mediaType": "image/png", "size": bytes.len()}))
                }).ok()
            }).unwrap_or(Value::Null)),
            _ => Err("Unknown clipboard operation".into()),
        }
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn clipboard_image_png(window: WebviewWindow) -> Result<Response, String> {
    tauri::async_runtime::spawn_blocking(move || {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let bytes = arboard::Clipboard::new()
            .ok()
            .and_then(|mut clipboard| png(&mut clipboard));
        Ok(Response::new(bytes.unwrap_or_default()))
    })
    .await
    .map_err(|error| error.to_string())?
}
