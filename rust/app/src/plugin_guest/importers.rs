use std::{
    collections::HashMap,
    fs::File,
    io::{Read, Seek, SeekFrom},
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tauri::{Emitter, EventTarget, Manager, WebviewWindow};
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use super::{
    Plugins,
    connections::call_provider,
    extensions::validate,
    field,
    streams::{Reader, Streams, WINDOW},
};
use crate::{
    app_lock::AppLock,
    dialogs::{self, Options},
};

const MAX_BYTES: u64 = 64 * 1024 * 1024;
const METADATA_SAMPLE: u64 = 128 * 1024;
const MAX_RECORDS: usize = 10_000;
const SELECTION_TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct Importers(Mutex<HashMap<(String, String), Selection>>);

struct Selection {
    file: File,
    name: String,
    size: u64,
    modified: Option<SystemTime>,
    expires: Instant,
}

impl Importers {
    pub(super) fn close(&self, owner: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|(label, _), _| owner.is_some_and(|owner| owner != label));
    }

    pub(super) fn release(&self, owner: &str, token: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .remove(&(owner.into(), token.into()))
            .is_some()
    }
}

impl Plugins {
    pub(super) async fn select_import_file(&self, window: WebviewWindow) -> Result<Value, String> {
        let selected = dialogs::select_path(
            window.clone(),
            Options::open_file("Select File", Default::default(), Vec::new()),
        )
        .await?;
        let Some(path) = selected else {
            return Ok(Value::Null);
        };
        tauri::async_runtime::spawn_blocking(move || {
            window.state::<AppLock>().require_unlocked()?;
            let mut file = File::open(&path).map_err(super::error)?;
            let metadata = file.metadata().map_err(super::error)?;
            if !metadata.is_file() || !(1..=MAX_BYTES).contains(&metadata.len()) {
                return Err("Plugin importer file is not a supported regular file".into());
            }
            let mut sample = vec![0; METADATA_SAMPLE.min(metadata.len()) as usize];
            file.read_exact(&mut sample).map_err(super::error)?;
            file.seek(SeekFrom::Start(0)).map_err(super::error)?;
            let name = path.file_name().and_then(|part| part.to_str()).unwrap_or("import").to_owned();
            let state = window.state::<Plugins>();
            let mut snapshots = state.importers.0.lock().unwrap();
            snapshots.retain(|_, selection| selection.expires > Instant::now());
            if snapshots.keys().filter(|(owner, _)| owner == window.label()).count() >= 8 || snapshots.len() >= 64 {
                return Err("Too many pending Plugin importer file selections".into());
            }
            let token = Uuid::new_v4().to_string();
            snapshots.insert((window.label().into(), token.clone()), Selection { file, name: name.clone(),
                size: metadata.len(), modified: metadata.modified().ok(), expires: Instant::now() + SELECTION_TTL });
            Ok(json!({"selectionToken": token, "fileName": name, "sample": STANDARD.encode(sample)}))
        }).await.map_err(super::error)?
    }

    pub(super) async fn detect_importer(
        &self,
        window: &WebviewWindow,
        request: &Value,
    ) -> Result<Value, String> {
        let sample = STANDARD
            .decode(field(request, "sample")?)
            .map_err(super::error)?;
        if sample.is_empty() || sample.len() as u64 > MAX_BYTES {
            return Err("Importer sample size is invalid".into());
        }
        let mut payload = json!({"sample": {"encoding": "base64", "data": ""}});
        import_metadata(request, &mut payload)?;
        let base = serde_json::to_vec(&payload).map_err(super::error)?.len();
        // Leave room for the original Provider request envelope.
        let limit = (127 * 1024usize).saturating_sub(base) / 4 * 3;
        payload["sample"]["data"] = json!(STANDARD.encode(&sample[..sample.len().min(limit)]));
        self.extension_invoke(window, &json!({"requestId": request["requestId"], "providerId": request["providerId"],
            "deadlineMs": request["deadlineMs"], "kind": "importer", "operation": "detect", "payload": payload})).await
    }

    pub(super) async fn parse_importer(
        &self,
        window: &WebviewWindow,
        request: &Value,
    ) -> Result<Value, String> {
        let provider_id = field(request, "providerId")?;
        let request_id = field(request, "requestId")?;
        let selection = self
            .importers
            .0
            .lock()
            .unwrap()
            .remove(&(
                window.label().into(),
                field(request, "selectionToken")?.into(),
            ))
            .filter(|selection| selection.expires > Instant::now())
            .ok_or("Plugin importer file selection expired")?;
        let running = self.extensions.register(window.label(), request_id)?;
        let deadline = request["deadlineMs"].as_u64().unwrap_or(30_000);
        if !(1..=300_000).contains(&deadline) {
            return Err("Extension Provider deadline is invalid".into());
        }
        let timeout = Duration::from_millis(deadline);
        let work = async {
            let mut file = tokio::fs::File::from_std(selection.file);
            let metadata = file.metadata().await.map_err(super::error)?;
            if !metadata.is_file()
                || metadata.len() != selection.size
                || metadata.modified().ok() != selection.modified
            {
                return Err("Plugin importer file changed after selection".into());
            }
            let app = window.app_handle();
            let (plugin, _) = self.extension_provider("importer", provider_id)?;
            let revision = self.permissions.revision(&plugin);
            self.authorize_resource(
                app,
                window.label(),
                &plugin,
                ("provider.importer", provider_id),
                "Import a user-selected file",
                None,
            )
            .await?;
            let guest = {
                let _guard = self.mutation.lock().await;
                self.assert_extension(app, &plugin, &revision)?;
                self.ensure(app, plugin.clone()).await?
            };
            let operation = format!("importer:{}", Uuid::new_v4());
            let input = format!("{operation}:input");
            let output = format!("{operation}:output");
            let mut receiver = Streams::expect(guest.peer(), output.clone())?;
            let mut payload = json!({"operationId": operation, "inputStreamId": input, "outputStreamId": output, "windowBytes": WINDOW});
            import_metadata(
                &json!({"fileName": selection.name, "mediaType": request["mediaType"]}),
                &mut payload,
            )?;
            if let Some(options) = request.get("options") {
                payload["options"] = options.clone();
            }
            let provider =
                call_provider(&guest, "importer", provider_id, "parse", payload, deadline);
            let transfer = async {
                receiver.opened().await?;
                let writer = Streams::open(guest.peer(), input)?;
                let upload = async {
                    let mut buffer = vec![0; WINDOW];
                    let mut bytes = 0;
                    loop {
                        let length = file.read(&mut buffer).await.map_err(super::error)?;
                        if length == 0 {
                            break;
                        }
                        bytes += length as u64;
                        if bytes > selection.size {
                            return Err("Plugin importer file grew while it was being read".into());
                        }
                        writer.write(&buffer[..length]).await?;
                    }
                    if bytes != selection.size
                        || file.metadata().await.map_err(super::error)?.modified().ok()
                            != selection.modified
                    {
                        return Err("Plugin importer file changed while it was being read".into());
                    }
                    writer.finish().await
                };
                let download = read_records(window, request_id, provider_id, receiver);
                let (_, records) = tokio::try_join!(upload, download)?;
                Ok::<_, String>(records)
            };
            let (result, records) = tokio::try_join!(provider, transfer)?;
            validate("ImporterParseResult", &result)?;
            self.assert_extension(app, &plugin, &revision)?;
            for (kind, total) in [
                ("draft", "parsed"),
                ("warning", "warnings"),
                ("error", "errors"),
            ] {
                let actual = records
                    .iter()
                    .filter(|record| record["type"] == kind)
                    .count();
                if result[total] != actual {
                    return Err(
                        "Importer completion counts do not match its streamed records".into(),
                    );
                }
            }
            Ok(json!({"providerId": provider_id, "result": result, "records": records}))
        };
        tokio::select! {
            biased;
            _ = running.token.cancelled() => Err("Plugin importer request was cancelled".into()),
            result = tokio::time::timeout(timeout, work) => result.map_err(|_| "Plugin importer exceeded its deadline")?,
        }
    }
}

fn import_metadata(request: &Value, payload: &mut Value) -> Result<(), String> {
    for (key, limit) in [("fileName", 1024), ("mediaType", 256)] {
        if let Some(text) = request[key].as_str().filter(|value| !value.is_empty()) {
            if text.contains('\0') || text.chars().count() > limit {
                return Err("Plugin importer metadata is invalid".into());
            }
            payload[key] = json!(text);
        }
    }
    Ok(())
}

async fn read_records(
    window: &WebviewWindow,
    request_id: &str,
    provider_id: &str,
    mut reader: Reader,
) -> Result<Vec<Value>, String> {
    let mut rows = Vec::new();
    let mut line = Vec::new();
    let mut total = 0;
    let mut commit = |bytes: &[u8]| -> Result<(), String> {
        let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        if bytes.is_empty() {
            return Ok(());
        }
        if rows.len() >= MAX_RECORDS {
            return Err("Plugin importer record count exceeded its limit".into());
        }
        let row = serde_json::from_slice(bytes).map_err(super::error)?;
        validate("ImporterRecord", &row)?;
        if row["type"] == "progress" {
            let _ = window.emit_to(
                EventTarget::webview_window(window.label()),
                "netcatty:plugins:importer-progress",
                json!({"requestId": request_id, "providerId": provider_id, "progress": row}),
            );
        }
        rows.push(row);
        Ok(())
    };
    while let Some(bytes) = reader.read().await? {
        total += bytes.len() as u64;
        if total > MAX_BYTES {
            return Err("Plugin importer output is too large".into());
        }
        let mut chunks = bytes.split_inclusive(|byte| *byte == b'\n');
        for chunk in chunks.by_ref() {
            if let Some(part) = chunk.strip_suffix(b"\n") {
                line.extend_from_slice(part);
                commit(&line)?;
                line.clear();
            } else {
                line.extend_from_slice(chunk);
            }
        }
    }
    commit(&line)?;
    Ok(rows)
}
