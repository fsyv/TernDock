use std::{fs, io, path::PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::app_lock::AppLock;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Query {
    pub(crate) path: String,
    #[serde(default)]
    pub(crate) folders_only: bool,
    filter_prefix: Option<String>,
    limit: Option<f64>,
}

impl Query {
    pub(crate) fn prefix(&self) -> String {
        self.filter_prefix
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
    }

    pub(crate) fn limit(&self) -> usize {
        self.limit
            .filter(|limit| limit.is_finite())
            .map_or(100, |limit| limit.clamp(1.0, 200.0) as usize)
    }

    pub(crate) fn valid(&self) -> bool {
        !self.path.is_empty() && !self.path.contains('\0')
    }
}

#[derive(Serialize)]
pub(crate) struct Entry {
    pub(crate) name: String,
    #[serde(rename = "type")]
    pub(crate) kind: &'static str,
}

pub(crate) fn failure(error: Option<&str>) -> Value {
    match error {
        Some(error) => json!({"success": false, "entries": [], "error": error}),
        None => json!({"success": false, "entries": []}),
    }
}

fn local_entries(query: Query) -> io::Result<Vec<Entry>> {
    let path = match query.path.strip_prefix('~') {
        Some(tail) => {
            let mut home = dirs::home_dir()
                .ok_or_else(|| io::Error::other("Missing home directory"))?
                .into_os_string();
            home.push(tail);
            PathBuf::from(home)
        }
        None => PathBuf::from(&query.path),
    };
    let prefix = query.prefix();
    let limit = query.limit();
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.to_lowercase().starts_with(&prefix) {
            continue;
        }
        let kind = entry.file_type()?;
        if query.folders_only
            && !kind.is_dir()
            && !(kind.is_symlink()
                && fs::metadata(entry.path()).is_ok_and(|metadata| metadata.is_dir()))
        {
            continue;
        }
        entries.push(Entry {
            name,
            kind: if kind.is_dir() {
                "directory"
            } else if kind.is_symlink() {
                "symlink"
            } else {
                "file"
            },
        });
        if entries.len() == limit {
            break;
        }
    }
    Ok(entries)
}

#[tauri::command]
pub async fn autocomplete_local_dir(window: WebviewWindow, query: Query) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    if !query.valid() {
        return Ok(failure(Some("Invalid directory path")));
    }
    let result = tokio::task::spawn_blocking(move || local_entries(query))
        .await
        .map_err(|error| error.to_string())?;
    window.state::<AppLock>().require_unlocked()?;
    Ok(match result {
        Ok(entries) => json!({"success": true, "entries": entries}),
        Err(_) => failure(None),
    })
}
