use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

use super::{
    Plugins,
    connections::call_provider,
    extensions::validate,
    field,
    runtime::Guest,
    streams::{Streams, WINDOW},
};

const MAX_BYTES: usize = 64 * 1024 * 1024;
const INLINE_BYTES: usize = 92_160;
const TTL: Duration = Duration::from_secs(300);

#[derive(Default)]
pub(super) struct SyncProviders(Mutex<HashMap<(String, String), Transfer>>);

struct Transfer {
    request_id: String,
    expires: Instant,
    data: TransferData,
}

enum TransferData {
    Read {
        bytes: Vec<u8>,
        offset: usize,
    },
    Write {
        request: Value,
        bytes: Vec<u8>,
        size: usize,
        next: u64,
    },
}

impl SyncProviders {
    pub(super) fn close(&self, owner: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|(label, _), _| owner.is_some_and(|owner| label != owner));
    }

    pub(super) fn cancel(&self, owner: &str, id: &str) -> bool {
        let mut transfers = self.0.lock().unwrap();
        let before = transfers.len();
        transfers.retain(|(label, _), transfer| label != owner || transfer.request_id != id);
        before != transfers.len()
    }

    fn add(&self, owner: &str, request_id: &str, data: TransferData) -> Result<Value, String> {
        let mut transfers = self.0.lock().unwrap();
        prune(&mut transfers);
        if transfers.len() >= 16
            || transfers.keys().filter(|(label, _)| label == owner).count() >= 8
            || transfers
                .iter()
                .any(|((label, _), transfer)| label == owner && transfer.request_id == request_id)
        {
            return Err(
                "Plugin sync transfer limit reached or request ID is already in use".into(),
            );
        }
        let id = Uuid::new_v4().to_string();
        transfers.insert(
            (owner.into(), id.clone()),
            Transfer {
                request_id: request_id.into(),
                expires: Instant::now() + TTL,
                data,
            },
        );
        Ok(json!(id))
    }

    fn read_chunk(&self, owner: &str, request: &Value) -> Result<Value, String> {
        let key = (owner.into(), field(request, "transferId")?.into());
        let mut transfers = self.0.lock().unwrap();
        prune(&mut transfers);
        let transfer = transfers
            .get_mut(&key)
            .filter(|transfer| request["requestId"] == transfer.request_id)
            .ok_or("Sync read transfer is not owned by this window")?;
        let TransferData::Read { bytes, offset } = &mut transfer.data else {
            return Err("Sync transfer is not a read".into());
        };
        let max = request["maxBytes"]
            .as_u64()
            .filter(|value| *value > 0)
            .unwrap_or(WINDOW as u64)
            .min(WINDOW as u64) as usize;
        let end = (*offset + max).min(bytes.len());
        let data = STANDARD.encode(&bytes[*offset..end]);
        *offset = end;
        transfer.expires = Instant::now() + TTL;
        let done = end == bytes.len();
        if done {
            transfers.remove(&key);
        }
        Ok(json!({"chunk": data, "done": done}))
    }

    fn write_chunk(&self, owner: &str, request: &Value) -> Result<Value, String> {
        let key = (owner.into(), field(request, "transferId")?.into());
        let mut transfers = self.0.lock().unwrap();
        prune(&mut transfers);
        let transfer = transfers
            .get_mut(&key)
            .ok_or("Sync write transfer is not owned by this window")?;
        let TransferData::Write {
            bytes, size, next, ..
        } = &mut transfer.data
        else {
            return Err("Sync transfer is not a write".into());
        };
        let result = (|| {
            if request["requestId"] != transfer.request_id
                || request["sequence"].as_u64() != Some(*next)
            {
                return Err("Sync write chunk request ID or sequence does not match".into());
            }
            let chunk = decode(request, "chunk", WINDOW)?;
            if chunk.is_empty() || bytes.len() + chunk.len() > *size {
                return Err("Sync write chunk size is invalid".into());
            }
            bytes.extend(&chunk);
            *next += 1;
            transfer.expires = Instant::now() + TTL;
            Ok(json!({"accepted": chunk.len()}))
        })();
        if result.is_err() {
            transfers.remove(&key);
        }
        result
    }

    fn take_write(&self, owner: &str, request: &Value) -> Result<(Value, Vec<u8>), String> {
        let key = (owner.into(), field(request, "transferId")?.into());
        let mut transfers = self.0.lock().unwrap();
        prune(&mut transfers);
        let transfer = transfers
            .remove(&key)
            .filter(|transfer| transfer.request_id == request["requestId"])
            .ok_or("Sync write transfer is not owned by this window")?;
        let TransferData::Write {
            request,
            bytes,
            size,
            ..
        } = transfer.data
        else {
            return Err("Sync transfer is not a write".into());
        };
        if bytes.len() != size {
            return Err("Sync write commit size does not match byteLength".into());
        }
        Ok((request, bytes))
    }
}

fn prune(state: &mut HashMap<(String, String), Transfer>) {
    let now = Instant::now();
    state.retain(|_, transfer| transfer.expires > now);
}

fn decode(request: &Value, field: &str, maximum: usize) -> Result<Vec<u8>, String> {
    let text = request[field]
        .as_str()
        .filter(|text| text.len() <= 4 * maximum.div_ceil(3))
        .ok_or("Plugin sync data is missing or too large")?;
    let bytes = STANDARD.decode(text).map_err(super::error)?;
    if bytes.len() > maximum {
        return Err("Plugin sync data is too large".into());
    }
    Ok(bytes)
}

fn validate_key(key: &str) -> Result<(), String> {
    if key.chars().count() > 1024 || key.contains('\0') {
        Err("Plugin sync object key is invalid".into())
    } else {
        Ok(())
    }
}

fn expected(request: &Value, payload: &mut Value, nullable: bool) -> Result<(), String> {
    if let Some(value) = request.get("expectedRevision") {
        if !(nullable && value.is_null())
            && !value.as_str().is_some_and(|text| {
                !text.is_empty() && text.chars().count() <= 256 && !text.contains('\0')
            })
        {
            return Err("Plugin sync expected revision is invalid".into());
        }
        payload["expectedRevision"] = value.clone();
    }
    Ok(())
}

impl Plugins {
    pub(super) async fn sync_request(
        &self,
        window: &WebviewWindow,
        operation: &str,
        request: &Value,
    ) -> Result<Value, String> {
        match operation {
            "readChunk" => return self.sync_providers.read_chunk(window.label(), request),
            "writeChunk" => return self.sync_providers.write_chunk(window.label(), request),
            "writeBegin" => {
                let size = request["byteLength"]
                    .as_u64()
                    .filter(|bytes| (1..=MAX_BYTES as u64).contains(bytes))
                    .ok_or("Plugin sync transfer size is invalid")?
                    as usize;
                validate_key(field(request, "key")?)?;
                field(request, "providerId")?;
                let transfer_id = self.sync_providers.add(
                    window.label(),
                    field(request, "requestId")?,
                    TransferData::Write {
                        request: request.clone(),
                        bytes: Vec::new(),
                        size,
                        next: 0,
                    },
                )?;
                return Ok(json!({"transferId": transfer_id, "windowBytes": WINDOW}));
            }
            "writeCommit" => {
                let (request, data) = self.sync_providers.take_write(window.label(), request)?;
                return self
                    .sync_object(window, "writeObject", &request, Some((data, true)))
                    .await;
            }
            "writeObject" => {
                let data = decode(request, "data", MAX_BYTES)?;
                return self
                    .sync_object(
                        window,
                        operation,
                        request,
                        Some((data, request["preferStream"] == true)),
                    )
                    .await;
            }
            "readObject" => return self.sync_object(window, operation, request, None).await,
            _ => {}
        }
        let provider = field(request, "providerId")?;
        let id = field(request, "requestId")?;
        let mut payload = json!({"operationId": format!("sync:{operation}:{}", Uuid::new_v4())});
        match operation {
            "connect" => {
                payload["configuration"] = request
                    .get("configuration")
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                if let Some(credential) = request.get("credential") {
                    payload["credential"] = credential.clone();
                }
            }
            "deleteObject" => {
                let key = field(request, "key")?;
                validate_key(key)?;
                payload["key"] = json!(key);
                expected(request, &mut payload, false)?;
            }
            "disconnect" | "getAccount" | "getCapabilities" => {}
            _ => return Err("Unknown plugin sync operation".into()),
        }
        self.extension_invoke(
            window,
            &json!({"kind": "sync", "operation": operation, "providerId": provider,
            "requestId": id, "deadlineMs": request["deadlineMs"], "payload": payload}),
        )
        .await
    }

    async fn sync_object(
        &self,
        window: &WebviewWindow,
        operation: &str,
        request: &Value,
        data: Option<(Vec<u8>, bool)>,
    ) -> Result<Value, String> {
        let provider = field(request, "providerId")?;
        let id = field(request, "requestId")?;
        let key = field(request, "key")?;
        validate_key(key)?;
        let deadline = request["deadlineMs"].as_u64().unwrap_or(30_000);
        if !(1..=300_000).contains(&deadline) {
            return Err("Plugin sync deadline is invalid".into());
        }
        let running = self.extensions.register(window.label(), id)?;
        let app = window.app_handle();
        let (plugin, _) = self.extension_provider("sync", provider)?;
        let revision = self.permissions.revision(&plugin);
        let task = async {
            self.authorize_resource(
                app,
                window.label(),
                &plugin,
                ("provider.sync", provider),
                "Use plugin encrypted sync storage",
                None,
            )
            .await?;
            let guest = {
                let _guard = self.mutation.lock().await;
                self.assert_extension(app, &plugin, &revision)?;
                self.ensure(app, plugin.clone()).await?
            };
            let result = if let Some((bytes, force_stream)) = data {
                write(
                    &guest,
                    provider,
                    key,
                    request,
                    bytes,
                    force_stream,
                    deadline,
                )
                .await?
            } else {
                let result = read(&guest, provider, key, deadline).await?;
                self.assert_extension(app, &plugin, &revision)?;
                return self.finish_read(window, id, key, result, request["preferStream"] == true);
            };
            self.assert_extension(app, &plugin, &revision)?;
            Ok(result)
        };
        tokio::select! {
            biased;
            _ = running.token.cancelled() => Err("Plugin sync request was cancelled".into()),
            result = tokio::time::timeout(Duration::from_millis(deadline), task) => result.map_err(|_| format!("Plugin sync {operation} exceeded its deadline"))?,
        }
    }

    fn finish_read(
        &self,
        window: &WebviewWindow,
        id: &str,
        key: &str,
        (meta, data): (Value, Option<Vec<u8>>),
        force_stream: bool,
    ) -> Result<Value, String> {
        let Some(bytes) = data else {
            return Ok(json!({"found": false, "key": key, "data": null}));
        };
        let mut result = json!({"found": true, "key": key, "revision": meta["revision"], "contentType": meta["contentType"]});
        if force_stream || bytes.len() > INLINE_BYTES {
            result["byteLength"] = json!(bytes.len());
            result["streamed"] = json!(true);
            result["transferId"] = self.sync_providers.add(
                window.label(),
                id,
                TransferData::Read { bytes, offset: 0 },
            )?;
        } else {
            result["data"] = json!(STANDARD.encode(bytes));
        }
        Ok(result)
    }
}

async fn read(
    guest: &Arc<Guest>,
    provider: &str,
    key: &str,
    deadline: u64,
) -> Result<(Value, Option<Vec<u8>>), String> {
    let id = format!("sync:read:{}", Uuid::new_v4());
    let stream_id = format!("{id}:output");
    let mut reader = Streams::expect(guest.peer(), stream_id.clone())?;
    let provider = call_provider(
        guest,
        "sync",
        provider,
        "readObject",
        json!({"operationId": id,
        "key": key, "outputStreamId": stream_id, "windowBytes": WINDOW}),
        deadline,
    );
    let download = async {
        reader.opened().await?;
        let mut bytes = Vec::new();
        while let Some(chunk) = reader.read().await? {
            if bytes.len() + chunk.len() > MAX_BYTES {
                return Err("Plugin sync data is too large".into());
            }
            bytes.extend(chunk);
        }
        Ok::<_, String>(bytes)
    };
    tokio::pin!(provider, download);
    let (result, early) = tokio::select! {
        result = &mut provider => (result?, None),
        bytes = &mut download => { let bytes = bytes?; (provider.await?, Some(bytes)) },
    };
    validate("SyncReadObjectResult", &result)?;
    if result["found"] != true {
        return Ok((result, None));
    }
    let bytes = if result["streamed"] == true {
        match early {
            Some(bytes) => bytes,
            None => download.await?,
        }
    } else {
        decode(&result, "data", INLINE_BYTES)?
    };
    if result["byteLength"].as_u64() != Some(bytes.len() as u64) {
        return Err("Plugin sync data size does not match byteLength".into());
    }
    Ok((result, Some(bytes)))
}

async fn write(
    guest: &Arc<Guest>,
    provider: &str,
    key: &str,
    request: &Value,
    bytes: Vec<u8>,
    force_stream: bool,
    deadline: u64,
) -> Result<Value, String> {
    let id = format!("sync:write:{}", Uuid::new_v4());
    let mut payload = json!({"operationId": id, "key": key, "byteLength": bytes.len()});
    expected(request, &mut payload, true)?;
    let result = if force_stream || bytes.len() > INLINE_BYTES {
        let input = format!("{id}:input");
        payload["inputStreamId"] = json!(input);
        payload["windowBytes"] = json!(WINDOW);
        let provider = call_provider(guest, "sync", provider, "writeObject", payload, deadline);
        let upload = async {
            let writer = Streams::open(guest.peer(), input)?;
            writer.write(&bytes).await?;
            writer.finish().await
        };
        let (result, _) = tokio::try_join!(provider, upload)?;
        result
    } else {
        payload["encoding"] = json!("base64");
        payload["data"] = json!(STANDARD.encode(bytes));
        call_provider(guest, "sync", provider, "writeObject", payload, deadline).await?
    };
    validate("SyncWriteObjectResult", &result)?;
    Ok(result)
}
