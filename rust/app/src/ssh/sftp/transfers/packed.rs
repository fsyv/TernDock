use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use russh::ChannelMsg;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::ipc::Channel as RendererChannel;
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::io::AsyncWriteExt;
use tokio::time::timeout;

use super::{Control, TRANSFER_EVENT, TransferError, TransferKey, Transfers, clock_ms, failed};
use crate::archive::packed as archive;
use crate::ssh::exec;
use crate::ssh::sftp::{FilenameEncoding, SftpSessions, filename_encoding};

const PROBE: &str = "if tar -czf - -C /dev ./null >/dev/null 2>&1; then printf NC_PACK_GZIP; elif tar -cf - -C /dev ./null >/dev/null 2>&1; then printf NC_PACK_TAR; else printf NC_PACK_UNSUPPORTED; fi";
const IDLE: Duration = Duration::from_secs(120);

#[derive(Default)]
pub struct PackedDownloads(Mutex<HashMap<TransferKey, Value>>);

impl PackedDownloads {
    pub(super) fn owner(&self, id: &str) -> Option<String> {
        self.0
            .lock()
            .unwrap()
            .keys()
            .find(|(_, transfer_id)| transfer_id == id)
            .map(|(owner, _)| owner.clone())
    }

    pub fn remove_window(&self, owner: &str) {
        self.0
            .lock()
            .unwrap()
            .retain(|(label, _), _| label != owner);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Registration {
    transfer_id: String,
    file_name: String,
    source_path: String,
    target_path: String,
    source_connection_id: Option<String>,
    source_host_id: Option<String>,
    source_host_label: Option<String>,
    packed_target_paths: Vec<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    transfer_id: String,
    sftp_id: String,
    remote_directory: String,
    names: Vec<String>,
    local_directory: PathBuf,
    encoding: Option<String>,
}

#[derive(Serialize)]
pub struct Progress {
    phase: &'static str,
    bytes: u64,
}

enum Outcome {
    Completed(u64),
    Fallback(&'static str),
}

fn key(window: &WebviewWindow, id: &str) -> TransferKey {
    (window.label().to_owned(), id.to_owned())
}

#[tauri::command]
pub fn register_packed_download(
    window: WebviewWindow,
    registration: Registration,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let id = &registration.transfer_id;
    if id.is_empty() || registration.packed_target_paths.is_empty() {
        return Err("Invalid packed download registration".into());
    }
    let state = window.state::<PackedDownloads>();
    let mut active = state.0.lock().unwrap();
    let key = key(&window, id);
    if active.keys().any(|(_, transfer_id)| transfer_id == id) {
        return Ok(json!({ "success": false, "reason": "Packed download is already registered" }));
    }
    let row = json!({
        "type": "queued", "transferId": id,
        "direction": "download", "controlKind": "packed-download",
        "isDirectory": true, "resumable": false, "retryable": false, "origin": "manual",
        "fileName": registration.file_name, "sourcePath": registration.source_path,
        "targetPath": registration.target_path, "sourceConnectionId": registration.source_connection_id,
        "sourceHostId": registration.source_host_id, "sourceHostLabel": registration.source_host_label,
        "packedTargetPaths": registration.packed_target_paths, "startedAt": clock_ms(),
        "sessionId": registration.source_connection_id, "transferred": 0, "totalBytes": 0,
    });
    active.insert(key, row.clone());
    let _ = window.app_handle().emit(TRANSFER_EVENT, row);
    Ok(json!({ "success": true }))
}

#[tauri::command]
pub fn list_active_packed_downloads(window: WebviewWindow) -> Vec<Value> {
    window
        .state::<PackedDownloads>()
        .0
        .lock()
        .unwrap()
        .values()
        .cloned()
        .collect()
}

#[tauri::command]
pub fn cancel_packed_download(window: WebviewWindow, transfer_id: &str) -> Value {
    super::cancel_transfer(window, transfer_id)
}

#[tauri::command]
pub fn finish_packed_download(
    window: WebviewWindow,
    transfer_id: &str,
    status: &str,
    error: Option<String>,
) -> Result<(), String> {
    if !matches!(status, "cancelled" | "failed" | "dismissed") {
        return Err("Invalid packed download status".into());
    }
    let state = window.state::<PackedDownloads>();
    let mut active = state.0.lock().unwrap();
    let key = key(&window, transfer_id);
    if let Some(row) = active.get(&key)
        && row["type"] != "queued"
    {
        drop(active);
        cancel_packed_download(window, transfer_id);
    } else if let Some(mut row) = active.remove(&key) {
        row["type"] = json!(status);
        row["error"] = json!(error);
        row["endedAt"] = json!(clock_ms());
        let _ = window.app_handle().emit(TRANSFER_EVENT, row);
    }
    Ok(())
}

#[tauri::command]
pub async fn download_packed_sftp(
    window: WebviewWindow,
    options: Download,
    progress: RendererChannel<Progress>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if options.transfer_id.is_empty() {
        return Err("Invalid packed download ID".into());
    }
    let id = &options.transfer_id;
    let state = window.state::<PackedDownloads>();
    let transfers = window.state::<Transfers>();
    let key = key(&window, id);
    let control = {
        let mut active = state.0.lock().unwrap();
        if active
            .keys()
            .any(|(owner, transfer_id)| transfer_id == id && owner != window.label())
        {
            return Err("Packed download belongs to another window".into());
        }
        let control = transfers.start_auxiliary(window.label(), id, 0)?;
        let row = active.entry(key.clone()).or_insert_with(|| {
            json!({
                "transferId": id, "direction": "download", "controlKind": "packed-download",
                "isDirectory": true, "resumable": false, "retryable": false, "origin": "manual",
                "fileName": options.names.join(", "), "sourcePath": options.remote_directory,
                "targetPath": options.local_directory, "startedAt": clock_ms(),
            })
        });
        row["phase"] = json!("transferring");
        row["type"] = json!("started");
        let _ = window.app_handle().emit(TRANSFER_EVENT, &*row);
        row["type"] = json!("progress");
        control
    };
    let report = |phase: &'static str, bytes: u64| {
        let _ = progress.send(Progress { phase, bytes });
        if let Some(row) = window
            .state::<PackedDownloads>()
            .0
            .lock()
            .unwrap()
            .get_mut(&key)
        {
            row["phase"] = json!(if phase == "extracting" {
                "extracting"
            } else {
                "transferring"
            });
            row["transferred"] = json!(bytes);
            let _ = window.app_handle().emit(TRANSFER_EVENT, &*row);
        }
    };
    let result = run(&window, &options, &control, report).await;
    let row = window
        .state::<PackedDownloads>()
        .0
        .lock()
        .unwrap()
        .remove(&key);
    let (kind, hint) = match &result {
        Ok(Outcome::Completed(bytes)) => (
            "completed",
            json!({ "transferred": bytes, "totalBytes": bytes }),
        ),
        Ok(Outcome::Fallback(_)) => ("dismissed", Value::Null),
        Err(TransferError::Cancelled | TransferError::Suspended) => ("cancelled", Value::Null),
        Err(TransferError::Failed(error)) => ("failed", json!({ "error": error })),
    };
    if let Some(mut row) = row {
        row["type"] = json!(kind);
        row["endedAt"] = json!(clock_ms());
        if let Some(extra) = hint.as_object() {
            row.as_object_mut().unwrap().extend(extra.clone());
        }
        let _ = window.app_handle().emit(TRANSFER_EVENT, row);
    }
    transfers.finish_auxiliary(window.label(), id, &control);
    match result {
        Ok(Outcome::Completed(_)) => Ok(json!({ "status": "completed" })),
        Ok(Outcome::Fallback(reason)) => Ok(json!({ "status": "fallback", "reason": reason })),
        Err(TransferError::Cancelled | TransferError::Suspended) => {
            Ok(json!({ "status": "cancelled" }))
        }
        Err(TransferError::Failed(error)) => Err(error),
    }
}

async fn run(
    window: &WebviewWindow,
    options: &Download,
    control: &Arc<Control>,
    report: impl Fn(&'static str, u64),
) -> Result<Outcome, TransferError> {
    if control.snapshot().phase.stopped() {
        return Err(control.stopped().await);
    }
    if !options.local_directory.is_absolute() || !options.remote_directory.starts_with('/') {
        return Err(failed("Invalid packed download paths"));
    }
    if options.names.len() > 1000 || options.remote_directory.chars().any(char::is_control) {
        return Ok(Outcome::Fallback("unsupported"));
    }
    let Some(selected) = archive::selection(&options.names).map_err(failed)? else {
        return Ok(Outcome::Fallback("unsupported"));
    };
    let connection = window
        .state::<SftpSessions>()
        .get(window.label(), &options.sftp_id)
        .map_err(failed)?;
    if connection.ssh.single_channel || connection.sudo {
        return Ok(Outcome::Fallback("unsupported"));
    }
    let encoding = filename_encoding(options.encoding.as_deref()).map_err(failed)?;
    if matches!(encoding, FilenameEncoding::Gb18030) || encoding.use_gb18030(&connection.gb18030) {
        return Ok(Outcome::Fallback("unsupported"));
    }
    let probe = tokio::select! {
        biased;
        error = control.stopped() => return Err(error),
        result = exec::run(&connection.ssh, PROBE.into(), Duration::from_secs(10), true) => result,
    };
    let gzip = match probe.as_deref().map(str::trim) {
        Ok("NC_PACK_GZIP") => true,
        Ok("NC_PACK_TAR") => false,
        Ok(_) => return Ok(Outcome::Fallback("unsupported")),
        Err(error) if error.contains("refused the SSH command") => {
            return Ok(Outcome::Fallback("unsupported"));
        }
        Err(error) => return Err(failed(error)),
    };
    let destination = tokio::fs::canonicalize(&options.local_directory)
        .await
        .map_err(failed)?;
    if !destination.is_dir() {
        return Err(failed("The packed download destination is not a directory"));
    }
    for name in &options.names {
        match tokio::fs::symlink_metadata(destination.join(name)).await {
            Ok(_) => return Ok(Outcome::Fallback("conflict")),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
    }
    let temp = tempfile::Builder::new()
        .prefix(".netcatty-packed-")
        .tempdir_in(&destination)
        .map_err(failed)?;
    let input = temp.path().join("archive.tar");
    let files = temp.path().join("files");
    tokio::fs::create_dir(&files).await.map_err(failed)?;
    let mut arguments = Vec::with_capacity(options.names.len());
    for name in &options.names {
        arguments.push(exec::quote_path(&format!("./{name}"), false));
    }
    let command = format!(
        "cd {} && export COPYFILE_DISABLE=1 && exec tar {} {}",
        exec::quote_path(&options.remote_directory, false),
        if gzip { "-czf -" } else { "-cf -" },
        arguments.join(" "),
    );
    if command.len() > 256 * 1024 {
        return Ok(Outcome::Fallback("unsupported"));
    }
    report("receiving", 0);
    let bytes = receive(&connection.ssh, command, &input, control, &report).await?;
    report("extracting", bytes);
    let control = control.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _temp = temp;
        let extracted = archive::unpack(&input, &files, gzip, &selected, || {
            control.snapshot().phase.stopped()
        });
        if control.snapshot().phase.stopped() {
            return Err(TransferError::Cancelled);
        }
        if !extracted.map_err(failed)? {
            return Ok(Outcome::Fallback("unsupported"));
        }
        if !control.try_commit() {
            return Err(TransferError::Cancelled);
        }
        match archive::publish_new(&files, &destination) {
            Ok(()) => Ok(Outcome::Completed(bytes)),
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                Ok(Outcome::Fallback("conflict"))
            }
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::Unsupported | ErrorKind::CrossesDevices
                ) =>
            {
                Ok(Outcome::Fallback("unsupported"))
            }
            Err(error) => Err(failed(error)),
        }
    })
    .await
    .map_err(failed)?
}

async fn receive(
    ssh: &crate::ssh::Transport,
    command: String,
    destination: &Path,
    control: &Control,
    report: &impl Fn(&'static str, u64),
) -> Result<u64, TransferError> {
    let mut file = tokio::fs::File::create_new(destination)
        .await
        .map_err(failed)?;
    let mut channel = tokio::select! {
        biased;
        error = control.stopped() => return Err(error),
        result = exec::open(ssh, command) => result.map_err(failed)?,
    };
    let result = async {
        let mut bytes = 0;
        let mut last = Instant::now();
        let mut stdout_finished = false;
        let mut exit = None;
        let mut stderr = Vec::new();
        loop {
            let msg = tokio::select! {
                biased;
                error = control.stopped() => return Err(error),
                result = timeout(IDLE, channel.wait()) => result.map_err(|_| failed("Timed out receiving packed download"))?,
            };
            match msg {
                Some(ChannelMsg::Data { data }) => {
                    file.write_all(&data).await.map_err(failed)?;
                    bytes += data.len() as u64;
                    if last.elapsed() >= Duration::from_millis(180) {
                        report("receiving", bytes);
                        last = Instant::now();
                    }
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => exec::capture(&mut stderr, &data),
                Some(ChannelMsg::Eof) => stdout_finished = true,
                Some(ChannelMsg::ExitStatus { exit_status }) => exit = Some(exit_status),
                Some(ChannelMsg::Close | ChannelMsg::ExitSignal { .. }) | None => break,
                _ => {}
            }
        }
        if !stdout_finished || exit != Some(0) {
            return Err(failed(format!("The remote archive did not complete: {}", String::from_utf8_lossy(&stderr).trim())));
        }
        file.sync_all().await.map_err(failed)?;
        Ok(bytes)
    }.await;
    if result.is_err() {
        exec::terminate(&channel).await;
    }
    result
}
