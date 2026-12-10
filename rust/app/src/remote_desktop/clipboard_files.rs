use std::{
    collections::HashMap,
    fs::{self, Metadata},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    time::SystemTime,
};

use base64::{
    Engine, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::display;
use crate::{
    app_lock::AppLock,
    dialogs::{self, Options as DialogOptions},
};

const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Default, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Action {
    #[default]
    Oneshot,
    Begin,
    Chunk,
    Finish,
    Abort,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    #[serde(default)]
    action: Action,
    file_name: Option<String>,
    default_dir: Option<PathBuf>,
    stream_id: Option<Uuid>,
    data: Option<String>,
    encoding: Option<String>,
    expected_bytes: Option<u64>,
}

#[derive(Default)]
struct Saves {
    selecting: HashMap<Uuid, String>,
    streams: HashMap<Uuid, (String, Output)>,
}

#[derive(Default)]
pub struct ClipboardFiles(Mutex<Saves>);

impl ClipboardFiles {
    pub fn close_window(&self, owner: &str) {
        let mut saves = self.0.lock().unwrap();
        saves.selecting.retain(|_, window| owner != window);
        saves.streams.retain(|_, (window, _)| owner != window);
    }
}

#[derive(PartialEq, Eq)]
struct Destination {
    len: u64,
    modified: Option<SystemTime>,
    created: Option<SystemTime>,
    #[cfg(unix)]
    device: u64,
    #[cfg(unix)]
    inode: u64,
}

impl Destination {
    fn read(path: &Path) -> io::Result<Option<Self>> {
        let Some(info) = metadata(path)? else {
            return Ok(None);
        };
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Some(Self {
            len: info.len(),
            modified: info.modified().ok(),
            created: info.created().ok(),
            #[cfg(unix)]
            device: info.dev(),
            #[cfg(unix)]
            inode: info.ino(),
        }))
    }
}

fn metadata(path: &Path) -> io::Result<Option<Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(info) => {
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if info.file_attributes() & 0x400 != 0 {
                    return Err(io::Error::other(
                        "Clipboard file destination is a reparse point",
                    ));
                }
            }
            if !info.is_file() || info.is_symlink() {
                return Err(io::Error::other(
                    "Clipboard file destination must be a regular file",
                ));
            }
            Ok(Some(info))
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

struct Output {
    destination: PathBuf,
    original: Option<Destination>,
    temp: NamedTempFile,
    written: u64,
}

impl Output {
    fn new(destination: PathBuf) -> io::Result<Self> {
        if !destination.is_absolute() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Clipboard destination must be absolute",
            ));
        }
        let parent = destination
            .parent()
            .ok_or_else(|| io::Error::other("Clipboard file has no parent directory"))?;
        let original = Destination::read(&destination)?;
        let temp = tempfile::Builder::new()
            .prefix(".netcatty-clipboard-")
            .tempfile_in(parent)?;
        Ok(Self {
            destination,
            original,
            temp,
            written: 0,
        })
    }

    fn write(&mut self, bytes: &[u8]) -> io::Result<u64> {
        self.temp.write_all(bytes)?;
        self.written += bytes.len() as u64;
        Ok(self.written)
    }

    fn finish(self, expected: Option<u64>) -> io::Result<Value> {
        if expected.is_some_and(|count| count != self.written) {
            return Err(io::Error::other(
                "Clipboard file transfer ended before all bytes were received",
            ));
        }
        self.temp.as_file().sync_all()?;
        if self.original.is_some() {
            if Destination::read(&self.destination)? != self.original {
                return Err(io::Error::other(
                    "Clipboard file destination changed during transfer",
                ));
            }
            self.temp.persist(&self.destination)?;
        } else {
            self.temp.persist_noclobber(&self.destination)?;
        }
        Ok(json!({ "ok": true, "filePath": self.destination, "bytesWritten": self.written }))
    }
}

fn suggested_path(name: Option<&str>, directory: Option<&Path>) -> PathBuf {
    let leaf = name
        .and_then(|name| name.rsplit(['/', '\\']).next())
        .filter(|name| !matches!(*name, "" | "." | "..") && !name.chars().any(char::is_control))
        .unwrap_or("clipboard-file");
    directory
        .filter(|path| path.is_absolute() && path.is_dir())
        .map_or_else(|| PathBuf::from(leaf), |directory| directory.join(leaf))
}

fn decode_data(data: Option<String>, utf8: bool) -> Result<Vec<u8>, String> {
    let data = data.unwrap_or_default();
    if utf8 {
        return Ok(data.into_bytes());
    }
    if data
        .bytes()
        .any(|byte| byte.is_ascii_whitespace() || matches!(byte, b'-' | b'_'))
    {
        let normalized = data
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .map(|byte| match byte {
                b'-' => b'+',
                b'_' => b'/',
                _ => byte,
            })
            .collect::<Vec<_>>();
        return BASE64.decode(normalized).map_err(display);
    }
    BASE64.decode(data).map_err(display)
}

async fn choose(window: WebviewWindow, options: Options) -> Result<Value, String> {
    let mode = options.action;
    let path = suggested_path(options.file_name.as_deref(), options.default_dir.as_deref());
    let selected = Uuid::new_v4();
    window
        .state::<ClipboardFiles>()
        .0
        .lock()
        .map_err(display)?
        .selecting
        .insert(selected, window.label().into());
    let destination = dialogs::select_path(
        window.clone(),
        DialogOptions::save_file(path, Vec::new()).with_title("Save Remote Clipboard File"),
    )
    .await;
    tauri::async_runtime::spawn_blocking(move || {
        let owner = window.label();
        let prepared = destination.and_then(|destination| {
            window.state::<AppLock>().require_unlocked()?;
            destination.map(Output::new).transpose().map_err(display)
        });
        let state = window.state::<ClipboardFiles>();
        let mut saves = state.0.lock().map_err(display)?;
        // The window may have closed while its native dialog was still open.
        if saves.selecting.remove(&selected).is_none() {
            return Ok(json!({ "ok": false, "canceled": true }));
        }
        let Some(mut output) = prepared? else {
            return Ok(json!({ "ok": false, "canceled": true }));
        };
        if matches!(mode, Action::Oneshot) {
            drop(saves);
            let bytes = decode_data(options.data, options.encoding.as_deref() == Some("utf8"))?;
            output.write(&bytes).map_err(display)?;
            return output.finish(None).map_err(display);
        }
        let destination = output.destination.clone();
        saves.streams.insert(selected, (owner.into(), output));
        Ok(json!({ "ok": true, "streamId": selected, "filePath": destination }))
    })
    .await
    .map_err(display)?
}

fn update(window: WebviewWindow, options: Options) -> Result<Value, String> {
    let id = options
        .stream_id
        .ok_or("Missing clipboard save stream ID")?;
    let state = window.state::<ClipboardFiles>();
    let mut saves = state.0.lock().map_err(display)?;
    let entry = saves
        .streams
        .get_mut(&id)
        .filter(|(owner, _)| owner == window.label());
    if matches!(options.action, Action::Abort) {
        if entry.is_some() {
            saves.streams.remove(&id);
        }
        return Ok(json!({ "ok": true }));
    }
    let (_, output) = entry.ok_or("Clipboard save stream not found")?;
    window.state::<AppLock>().require_unlocked()?;
    if matches!(options.action, Action::Chunk) {
        let bytes = decode_data(options.data, false)?;
        return match output.write(&bytes) {
            Ok(written) => Ok(json!({ "ok": true, "bytesWritten": written })),
            Err(error) => {
                saves.streams.remove(&id);
                Err(display(error))
            }
        };
    }
    let (_, output) = saves.streams.remove(&id).unwrap();
    drop(saves);
    output.finish(options.expected_bytes).map_err(display)
}

#[tauri::command]
pub async fn save_remote_clipboard_file(window: WebviewWindow, options: Options) -> Value {
    let result = match options.action {
        Action::Oneshot | Action::Begin => choose(window, options).await,
        Action::Chunk | Action::Finish | Action::Abort => {
            tauri::async_runtime::spawn_blocking(move || update(window, options))
                .await
                .map_err(display)
                .and_then(|result| result)
        }
    };
    result.unwrap_or_else(|error| json!({ "ok": false, "error": error }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_abort_and_incomplete_finish_preserve_an_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("original.dat");
        fs::write(&target, b"original").unwrap();
        let mut output = Output::new(target.clone()).unwrap();
        assert_eq!(output.write(b"partial").unwrap(), 7);
        drop(output);
        assert_eq!(fs::read(&target).unwrap(), b"original");
        let mut output = Output::new(target.clone()).unwrap();
        output.write(b"partial").unwrap();
        assert!(output.finish(Some(10)).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"original");
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn clipboard_commits_sequential_chunks_and_protects_an_intervening_file() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("文件.bin");
        let mut output = Output::new(target.clone()).unwrap();
        output.write(&[0, 255]).unwrap();
        output.write(b"clipboard").unwrap();
        assert!(!target.exists());
        let result = output.finish(Some(11)).unwrap();
        assert_eq!(result["bytesWritten"], 11);
        assert_eq!(fs::read(&target).unwrap(), b"\x00\xffclipboard");
        let altered = dir.path().join("altered.dat");
        let mut output = Output::new(altered.clone()).unwrap();
        output.write(b"replacement").unwrap();
        fs::write(&altered, b"created meanwhile").unwrap();
        assert!(output.finish(None).is_err());
        assert_eq!(fs::read(&altered).unwrap(), b"created meanwhile");
    }
}
