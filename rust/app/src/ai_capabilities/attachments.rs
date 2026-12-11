use std::{path::Path, sync::Arc};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

// Keep the per-file limit used by the existing attachment picker.
const MAX_BYTES: usize = 20 * 1024 * 1024;

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Input {
    filename: String,
    media_type: String,
    file_path: String,
    base64_data: String,
}

pub(super) struct Attachment {
    filename: String,
    media_type: String,
    file_path: Option<String>,
    bytes: Option<Vec<u8>>,
}

fn absolute_path(value: &str) -> Option<String> {
    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    std::path::absolute(value)
        .ok()?
        .into_os_string()
        .into_string()
        .ok()
}

pub(super) fn merge(entries: &mut Vec<Arc<Attachment>>, inputs: Vec<Input>) -> Result<(), String> {
    let incoming = inputs
        .into_iter()
        .map(Attachment::new)
        .collect::<Result<Vec<_>, _>>()?;
    for attachment in incoming.into_iter().flatten().map(Arc::new) {
        if let Some(previous) = entries
            .iter_mut()
            .find(|item| item.key() == attachment.key())
        {
            *previous = attachment;
        } else {
            entries.push(attachment);
        }
    }
    Ok(())
}

impl Attachment {
    fn new(input: Input) -> Result<Option<Self>, String> {
        let file_path = absolute_path(&input.file_path);
        let bytes = if input.base64_data.is_empty() {
            None
        } else {
            if input.base64_data.len() > MAX_BYTES.div_ceil(3) * 4 {
                return Err("Attachment exceeds the attachment size limit.".into());
            }
            let bytes = STANDARD
                .decode(input.base64_data)
                .map_err(|_| "Invalid attachment data.")?;
            if bytes.len() > MAX_BYTES {
                return Err("Attachment exceeds the attachment size limit.".into());
            }
            Some(bytes)
        };
        if bytes.is_none() && file_path.is_none() {
            return Ok(None);
        }
        let value_or = |value: &str, fallback: &str| match value.trim() {
            "" => fallback.to_owned(),
            value => value.to_owned(),
        };
        Ok(Some(Self {
            filename: value_or(&input.filename, "attachment"),
            media_type: value_or(&input.media_type, "application/octet-stream"),
            file_path,
            bytes,
        }))
    }

    fn key(&self) -> &str {
        self.file_path.as_deref().unwrap_or(&self.filename)
    }

    fn summary(&self) -> Value {
        let mut result = json!({"filename":self.filename,"mediaType":self.media_type});
        if let Some(path) = &self.file_path {
            result["filePath"] = json!(path);
        }
        if let Some(bytes) = &self.bytes {
            result["sizeBytes"] = json!(bytes.len());
        }
        result
    }

    async fn content(&self, max_bytes: u64) -> Result<Value, String> {
        let data;
        let bytes = match &self.bytes {
            Some(bytes) => bytes.as_slice(),
            None => {
                let path = self
                    .file_path
                    .as_deref()
                    .ok_or("Attachment content is unavailable.")?;
                let metadata = tokio::fs::metadata(path)
                    .await
                    .map_err(|error| error.to_string())?;
                if !metadata.is_file() {
                    return Err("Attachment is not a regular file.".into());
                }
                if metadata.len() > max_bytes {
                    return Err("Attachment exceeds the requested size limit.".into());
                }
                let file = tokio::fs::File::open(path)
                    .await
                    .map_err(|error| error.to_string())?;
                let mut read = Vec::new();
                file.take(max_bytes + 1)
                    .read_to_end(&mut read)
                    .await
                    .map_err(|error| error.to_string())?;
                data = read;
                &data
            }
        };
        if bytes.len() as u64 > max_bytes {
            return Err("Attachment exceeds the requested size limit.".into());
        }
        let mut result = self.summary();
        result["ok"] = json!(true);
        result["sizeBytes"] = json!(bytes.len());
        result["base64Data"] = json!(STANDARD.encode(bytes));
        if is_text(&self.filename, &self.media_type) {
            result["text"] = json!(String::from_utf8_lossy(bytes));
        }
        Ok(result)
    }
}

fn is_text(filename: &str, media_type: &str) -> bool {
    let mime = media_type.to_ascii_lowercase();
    let extension = Path::new(filename)
        .extension()
        .and_then(|item| item.to_str())
        .unwrap_or("");
    mime.starts_with("text/")
        || mime.ends_with("+json")
        || mime.ends_with("+xml")
        || matches!(
            mime.strip_prefix("application/"),
            Some(
                "json"
                    | "xml"
                    | "javascript"
                    | "x-javascript"
                    | "typescript"
                    | "yaml"
                    | "x-yaml"
                    | "toml"
                    | "csv"
                    | "x-ndjson"
                    | "ndjson"
            )
        )
        || matches!(
            extension.to_ascii_lowercase().as_str(),
            "txt"
                | "md"
                | "markdown"
                | "json"
                | "jsonc"
                | "jsonl"
                | "yaml"
                | "yml"
                | "toml"
                | "ini"
                | "csv"
                | "tsv"
                | "xml"
                | "html"
                | "css"
                | "js"
                | "jsx"
                | "ts"
                | "tsx"
                | "mjs"
                | "cjs"
                | "py"
                | "sh"
                | "bash"
                | "zsh"
                | "fish"
                | "rs"
                | "go"
                | "java"
                | "kt"
                | "rb"
                | "php"
                | "sql"
                | "log"
                | "conf"
                | "cfg"
        )
}

pub(super) fn list(entries: &[Arc<Attachment>]) -> Value {
    json!({"ok":true,"attachments": entries.iter().map(|attachment| attachment.summary()).collect::<Vec<_>>()})
}

pub(super) async fn read(entries: &[Arc<Attachment>], params: &Value) -> Result<Value, String> {
    let path = params["filePath"].as_str().and_then(absolute_path);
    let name = params["filename"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty());
    if path.is_none() && name.is_none() {
        return Err("filePath or filename is required.".into());
    }
    let entry = entries
        .iter()
        .find(|attachment| {
            name == Some(attachment.filename.as_str())
                || path
                    .as_ref()
                    .is_some_and(|path| attachment.file_path.as_ref() == Some(path))
        })
        .ok_or("Attachment is not registered for this chat session.")?;
    let maximum = params["maxBytes"]
        .as_u64()
        .unwrap_or(MAX_BYTES as u64)
        .min(MAX_BYTES as u64);
    entry.content(maximum).await
}
