use std::path::PathBuf;

use clipboard_win::{Clipboard, raw};
use serde_json::Value;

use super::{describe, uri_files};

fn registered_bytes(name: &str) -> Option<Vec<u8>> {
    let format = raw::register_format(name)?.get();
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
    let mut text = Vec::new();
    if raw::get_string(&mut text).is_err() {
        return Vec::new();
    }
    uri_files(&String::from_utf8_lossy(&text))
}
