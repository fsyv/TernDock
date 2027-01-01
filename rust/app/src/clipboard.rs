use std::{collections::HashSet, fs, io::Write, path::PathBuf};

use image::{ExtendedColorType, ImageEncoder, codecs::png::PngEncoder};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Response};

#[cfg(windows)]
mod windows;

#[cfg(target_os = "macos")]
use netcatty_macos_login::pasteboard::on_main as access;
#[cfg(target_os = "macos")]
pub(crate) use netcatty_macos_login::pasteboard::text as read_text;

#[cfg(not(target_os = "macos"))]
fn access<T>(work: impl FnOnce() -> T) -> T {
    work()
}

/// Only the classified representation of one pasteboard owner may leave the Mac.
/// A terminal's explicit local Paste still uses the ordinary clipboard API.
#[cfg(target_os = "macos")]
pub(crate) fn sync_text(expected: Option<u64>) -> Result<String, String> {
    use netcatty_macos_login::pasteboard::{self, Content};
    access(|| {
        let (revision, kind) = pasteboard::content();
        if expected.is_some_and(|rev| rev != revision) {
            return Err("剪贴板已变化，请重新复制。".into());
        }
        if kind != Content::Text {
            return Ok(String::new());
        }
        let text = read_text()?;
        if revision != pasteboard::change_count() {
            return Err("剪贴板已变化，请重新复制。".into());
        }
        Ok(text)
    })
}

/// One IPC read for both formats. A one-byte tag distinguishes UTF-8 (1)
/// and PNG (2). An empty response means there is no shareable item.
#[cfg(target_os = "macos")]
#[tauri::command]
pub async fn clipboard_for_sync(window: WebviewWindow, include_image: bool) -> Result<Response, String> {
    use netcatty_macos_login::pasteboard::{self, Content};
    tauri::async_runtime::spawn_blocking(move || {
        let lock = window.state::<crate::app_lock::AppLock>();
        lock.require_unlocked()?;
        let (revision, kind) = pasteboard::content();
        let mut bytes = Vec::new();
        match kind {
            Content::Text => {
                bytes.push(1);
                bytes.extend_from_slice(sync_text(Some(revision))?.as_bytes());
            }
            Content::Image if include_image => {
                let image = png().ok_or("无法读取剪贴板图片")?;
                bytes.push(2);
                bytes.extend_from_slice(&image);
            }
            _ => {}
        }
        lock.require_unlocked()?;
        if revision != pasteboard::change_count() {
            return Err("剪贴板已变化，请重新复制。".to_owned());
        }
        Ok(Response::new(bytes))
    }).await.map_err(|error| error.to_string())?
}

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
    let paths = access(|| arboard::Clipboard::new().and_then(|mut c| c.get().file_list()));
    let files = describe(paths.unwrap_or_default());
    if !files.is_empty() {
        return files;
    }
    uri_files(&read_text().unwrap_or_default())
}

#[cfg(windows)]
pub(crate) use windows::bootstrap_reader;

/// Observe ownership changes without reading (or retaining) clipboard contents.
#[cfg(windows)]
pub(crate) fn revision() -> Option<u64> {
    clipboard_win::raw::seq_num().map(|n| u64::from(n.get()))
}

#[cfg(target_os = "macos")]
pub(crate) fn revision() -> Option<u64> {
    Some(netcatty_macos_login::pasteboard::change_count())
}

#[cfg(not(target_os = "macos"))]
fn read_text() -> Result<String, String> {
    let mut clipboard = arboard::Clipboard::new().map_err(|error| error.to_string())?;
    match clipboard.get_text() {
        Ok(text) => Ok(text),
        Err(arboard::Error::ContentNotAvailable) => Ok(String::new()),
        Err(error) => Err(error.to_string()),
    }
}

pub(crate) fn write_text(value: String) -> Result<(), String> {
    access(|| arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_text(value)))
        .map_err(|error| error.to_string())
}

pub(crate) async fn text(value: Option<String>) -> Result<Option<String>, String> {
    if let Some(value) = value {
        return tauri::async_runtime::spawn_blocking(move || write_text(value).map(|_| None))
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

fn read_image() -> Option<arboard::ImageData<'static>> {
    #[cfg(not(target_os = "macos"))]
    return arboard::Clipboard::new().ok()?.get_image().ok();
    #[cfg(target_os = "macos")]
    {
        let bytes = netcatty_macos_login::pasteboard::image_bytes()?;
        let rgba = image::load_from_memory(&bytes).ok()?.into_rgba8();
        Some(arboard::ImageData {
            width: rgba.width() as usize,
            height: rgba.height() as usize,
            bytes: rgba.into_raw().into(),
        })
    }
}

fn png() -> Option<Vec<u8>> {
    let raw = read_image()?;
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
            "hasImage" => Ok(json!(read_image()
                .is_some_and(|image| image.width > 0 && image.height > 0))),
            "image" => Ok(png().and_then(|bytes| {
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
        let bytes = png();
        Ok(Response::new(bytes.unwrap_or_default()))
    })
    .await
    .map_err(|error| error.to_string())?
}
