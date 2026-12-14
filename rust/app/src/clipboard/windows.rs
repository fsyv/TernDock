use std::{
    io::{Read, Write},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::{io::AsyncWriteExt, process::Command, sync::Mutex};

use clipboard_win::{Clipboard, raw};
use serde_json::Value;

use super::{describe, uri_files};

// GetClipboardData can call injected Windows clipboard providers. A heap
// failure in a provider cannot be caught by Rust. Isolate text and file reads
// (which include a text fallback) in a short-lived process with private pipes.
const READER: &str = "--internal-clipboard-reader";
pub(super) const TEXT: u8 = 1;
pub(super) const FILES: u8 = 2;
static READER_LOCK: Mutex<()> = Mutex::const_new(());

pub(crate) fn bootstrap_reader() -> Option<i32> {
    if std::env::args_os().nth(1)?.to_str()? != READER {
        return None;
    }
    let mut request = [0; 5];
    if std::io::stdin().read_exact(&mut request).is_err() {
        return Some(1);
    }
    let response = match &request {
        [b'T', b'D', b'C', 1, TEXT] => super::read_text().ok().map(String::into_bytes),
        [b'T', b'D', b'C', 1, FILES] => serde_json::to_vec(&clipboard_files()).ok(),
        _ => None,
    };
    let Some(bytes) = response else {
        return Some(1);
    };
    let mut out = std::io::stdout().lock();
    Some(i32::from(
        out.write_all(&bytes).and_then(|_| out.flush()).is_err(),
    ))
}

pub(super) async fn read(kind: u8) -> Result<Vec<u8>, String> {
    if kind == TEXT && !clipboard_win::is_format_avail(clipboard_win::formats::CF_UNICODETEXT) {
        return Ok(Vec::new());
    }
    let sequence = raw::seq_num();
    let operation = async {
        let _guard = READER_LOCK.lock().await;
        let mut child = Command::new(std::env::current_exe()?)
            .arg(READER)
            .creation_flags(0x08000000) // CREATE_NO_WINDOW
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut input = child
            .stdin
            .take()
            .ok_or_else(|| std::io::Error::other("Missing clipboard pipe"))?;
        input.write_all(&[b'T', b'D', b'C', 1, kind]).await?;
        drop(input);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(Duration::from_secs(5), operation)
        .await
        .map_err(|_| "Clipboard reader timed out")?
        .map_err(|_| "Clipboard reader unavailable")?;
    accept_response(
        output.status.success(),
        sequence == raw::seq_num(),
        output.stdout,
    )
}

fn accept_response(success: bool, unchanged: bool, bytes: Vec<u8>) -> Result<Vec<u8>, String> {
    if !success || !unchanged {
        return Err("Clipboard changed or could not be read".into());
    }
    Ok(bytes)
}

#[test]
fn clipboard_reader_rejects_partial_and_stale_output() {
    let payload = "TD 中文\r\n📄".as_bytes().to_vec();
    assert!(accept_response(false, true, payload.clone()).is_err());
    assert!(accept_response(true, false, payload.clone()).is_err());
    assert_eq!(
        accept_response(true, true, payload.clone()).unwrap(),
        payload
    );
}

fn registered_bytes(name: &str) -> Option<Vec<u8>> {
    let format = raw::register_format(name)?.get();
    if !clipboard_win::is_format_avail(format) {
        return None;
    }
    let mut bytes = Vec::new();
    raw::get_vec(format, &mut bytes).ok()?;
    Some(bytes)
}

fn file_names(bytes: &[u8], wide: bool) -> Vec<Value> {
    let names = if wide {
        let units: Vec<_> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .copied()
            .map(u16::from_le_bytes)
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    describe(
        names
            .split('\0')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(PathBuf::from),
    )
}

fn drop_files(bytes: &[u8]) -> Vec<Value> {
    let Some(header) = bytes.get(..20) else {
        return Vec::new();
    };
    let offset = u32::from_le_bytes(header[..4].try_into().unwrap()) as usize;
    if offset < header.len() || offset >= bytes.len() {
        return Vec::new();
    }
    file_names(&bytes[offset..], header[16..20] != [0; 4])
}

pub(super) fn clipboard_files() -> Vec<Value> {
    let Ok(_open) = Clipboard::new_attempts(10) else {
        return Vec::new();
    };
    for format in ["text/uri-list", "text/x-moz-url"] {
        if let Some(bytes) = registered_bytes(format) {
            let text = String::from_utf8_lossy(&bytes);
            let files = uri_files(text.trim_end_matches('\0'));
            if !files.is_empty() {
                return files;
            }
        }
    }
    let mut paths = Vec::new();
    if raw::get_file_list_path(&mut paths).is_ok() {
        let files = describe(paths);
        if !files.is_empty() {
            return files;
        }
    }
    for format in ["CF_HDROP", "FileDrop", "FileNameW", "FileName"] {
        let Some(bytes) = registered_bytes(format) else {
            continue;
        };
        let files = match format {
            "FileNameW" => file_names(&bytes, true),
            "FileName" => file_names(&bytes, false),
            _ => drop_files(&bytes),
        };
        if !files.is_empty() {
            return files;
        }
    }
    if !clipboard_win::is_format_avail(clipboard_win::formats::CF_UNICODETEXT) {
        return Vec::new();
    }
    let mut text = Vec::new();
    if raw::get_string(&mut text).is_err() {
        return Vec::new();
    }
    uri_files(&String::from_utf8_lossy(&text))
}
