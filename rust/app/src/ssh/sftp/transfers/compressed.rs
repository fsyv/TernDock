mod remote;

use std::collections::HashMap;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::timeout;

use super::{Control, Phase, TRANSFER_EVENT, TransferError, Transfers, clock_ms, failed};
use crate::archive::compress;
use crate::ssh::exec;
use crate::ssh::sftp::{SftpConnection, SftpSessions, path_text, scp};

#[derive(Default)]
pub struct CompressedUploads(Mutex<Registry>);

type Destination = (String, u16, String);
type DestinationLocks = HashMap<Destination, Weak<AsyncMutex<()>>>;

#[derive(Default)]
struct Registry {
    active: HashMap<String, Arc<Upload>>,
    destinations: DestinationLocks,
    support: HashMap<String, (bool, Instant)>,
}

impl CompressedUploads {
    fn destination(&self, connection: &SftpConnection, target: String) -> Arc<AsyncMutex<()>> {
        let key = (
            connection.ssh.hostname.to_ascii_lowercase(),
            connection.ssh.port,
            target,
        );
        let mut state = self.0.lock().unwrap();
        state.destinations.retain(|_, lock| lock.strong_count() > 0);
        if let Some(lock) = state.destinations.get(&key).and_then(Weak::upgrade) {
            return lock;
        }
        let lock = Arc::new(AsyncMutex::new(()));
        state.destinations.insert(key, Arc::downgrade(&lock));
        lock
    }

    async fn supports_tar(&self, sftp_id: &str, connection: &SftpConnection) -> bool {
        if connection.ssh.single_channel
            || connection
                .gb18030
                .load(std::sync::atomic::Ordering::Acquire)
        {
            return false;
        }
        const CACHE_TTL: Duration = Duration::from_secs(10);
        if let Some((supported, _)) = self
            .0
            .lock()
            .unwrap()
            .support
            .get(sftp_id)
            .filter(|(_, at)| at.elapsed() < CACHE_TTL)
            .copied()
        {
            return supported;
        }
        let supported = exec::run(
            &connection.ssh,
            "tar --version".into(),
            Duration::from_secs(15),
            true,
        )
        .await
        .is_ok_and(|version| !version.trim().is_empty());
        let mut state = self.0.lock().unwrap();
        state.support.retain(|_, (_, at)| at.elapsed() < CACHE_TTL);
        if state.support.len() < 64 {
            state
                .support
                .insert(sftp_id.to_owned(), (supported, Instant::now()));
        }
        supported
    }

    fn job(&self, id: &str) -> Option<Arc<Upload>> {
        self.0.lock().unwrap().active.get(id).cloned()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    compression_id: String,
    folder_path: PathBuf,
    target_path: String,
    sftp_id: String,
    folder_name: String,
    #[serde(default)]
    total_bytes: u64,
    #[serde(default)]
    lifecycle_epoch: u64,
}

struct Upload {
    id: String,
    window: WebviewWindow,
    control: Arc<Control>,
    total: u64,
    scp: bool,
    phase: Mutex<&'static str>,
}

impl Upload {
    fn event(&self, kind: &str, extra: Value) {
        self.emit(*self.phase.lock().unwrap(), kind, extra);
    }

    fn emit(&self, phase: &str, kind: &str, extra: Value) {
        let state = self.control.snapshot();
        let mut event = json!({
            "type": kind, "transferId": self.id, "lifecycleEpoch": state.epoch,
            "phase": phase,
            "lifecycleState": match kind {
                "pausing" => "pausing",
                "paused" => "paused",
                "failed" => "failed",
                "cancelled" => "cancelled",
                "completed" => "completed",
                _ => "transferring",
            },
        });
        if let Some(fields) = extra.as_object() {
            event.as_object_mut().unwrap().extend(fields.clone());
        }
        let _ = self.window.app_handle().emit(TRANSFER_EVENT, event);
    }

    fn progress(&self, percent: u64) {
        let phase = self.phase.lock().unwrap();
        if self.control.snapshot().phase != Phase::Running {
            return;
        }
        let transferred = share(self.total, percent.min(100), 100);
        self.emit(
            *phase,
            "progress",
            json!({ "transferred": transferred, "totalBytes": self.total, "speed": 0 }),
        );
    }

    async fn boundary(&self) -> Result<(), TransferError> {
        loop {
            let state = self.control.snapshot();
            match state.phase {
                Phase::Running => return Ok(()),
                Phase::Pausing => {
                    let phase = self.phase.lock().unwrap();
                    self.control.acknowledge_pause(state.epoch);
                    let paused = self.control.snapshot();
                    if paused.phase == Phase::Paused && paused.epoch == state.epoch {
                        self.emit(*phase, "paused", Value::Null);
                    }
                }
                Phase::Paused | Phase::Resuming => {
                    self.control.phase_after(state.epoch, state.phase).await?;
                }
                _ => return Err(TransferError::Cancelled),
            }
        }
    }
}

fn share(base: u64, bytes: u64, total: u64) -> u64 {
    if total == 0 {
        return 0;
    }
    (u128::from(base) * u128::from(bytes.min(total)) / u128::from(total)) as u64
}

#[tauri::command]
pub async fn check_compressed_upload_support(window: WebviewWindow, sftp_id: String) -> Value {
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return json!({ "supported": false, "localTar": false, "remoteTar": false, "error": error });
    }
    let connection = match window.state::<SftpSessions>().get(window.label(), &sftp_id) {
        Ok(connection) => connection,
        Err(error) => {
            return json!({ "supported": false, "localTar": true, "remoteTar": false, "error": error });
        }
    };
    let supported = window
        .state::<CompressedUploads>()
        .supports_tar(&sftp_id, &connection)
        .await;
    json!({ "supported": supported, "localTar": true, "remoteTar": supported })
}

#[tauri::command]
pub async fn start_compressed_upload(
    window: WebviewWindow,
    request: Request,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let id = &request.compression_id;
    if id.is_empty() || !request.folder_path.is_absolute() {
        return Err("Invalid compressed upload source".into());
    }
    remote::validate(&request.target_path, &request.folder_name)?;
    let connection = window
        .state::<SftpSessions>()
        .get(window.label(), &request.sftp_id)?;
    let uploads = window.state::<CompressedUploads>();
    let transfers = window.state::<Transfers>();
    let job =
        {
            let mut state = uploads.0.lock().unwrap();
            if state.active.contains_key(id) {
                return Err("Compressed upload is already active".into());
            }
            let job = Arc::new(Upload {
                id: id.clone(),
                window: window.clone(),
                control: transfers.start_auxiliary(window.label(), id, request.lifecycle_epoch)?,
                total: request.total_bytes,
                scp: connection.is_scp(),
                phase: Mutex::new("compressing"),
            });
            job.event("started", json!({
            "direction": "upload", "fileName": format!("{} (compressed)", request.folder_name),
            "sourcePath": request.folder_path,
            "targetPath": remote::join(&request.target_path, &request.folder_name),
            "totalBytes": job.total, "isDirectory": true, "controlKind": "compressed-upload",
            "startedAt": clock_ms(),
        }));
            state.active.insert(id.clone(), job.clone());
            job
        };
    let result = perform(&uploads, &job, &request, &connection).await;
    let outcome = match result {
        Ok(()) => {
            job.event(
                "completed",
                json!({"transferred": job.total, "totalBytes": job.total, "endedAt": clock_ms()}),
            );
            json!({ "compressionId": id, "success": true })
        }
        Err(TransferError::Cancelled | TransferError::Suspended) => {
            job.event("cancelled", json!({"endedAt": clock_ms()}));
            json!({ "compressionId": id, "cancelled": true, "error": "Upload cancelled" })
        }
        Err(TransferError::Failed(error)) => {
            job.event("failed", json!({"error": error, "endedAt": clock_ms()}));
            json!({ "compressionId": id, "error": error })
        }
    };
    transfers.finish_auxiliary(window.label(), id, &job.control);
    uploads.0.lock().unwrap().active.remove(id);
    Ok(outcome)
}

#[tauri::command]
pub async fn pause_compressed_upload(window: WebviewWindow, compression_id: String) -> Value {
    let Some(job) = window.state::<CompressedUploads>().job(&compression_id) else {
        return unavailable();
    };
    let initial = {
        let phase = job.phase.lock().unwrap();
        if job.scp && *phase == "uploading" {
            return json!({ "success": false, "reason": "Pause is unavailable while sending an SCP archive" });
        }
        let initial = job.control.request_pause();
        if initial.phase.stopped() {
            return unavailable();
        }
        if initial.phase == Phase::Paused {
            return json!({ "success": true, "deferred": false, "lifecycleEpoch": initial.epoch });
        }
        job.emit(*phase, "pausing", Value::Null);
        if *phase == "extracting" {
            return json!({ "success": true, "deferred": true, "lifecycleEpoch": initial.epoch });
        }
        initial
    };
    match job.control.phase_after(initial.epoch, Phase::Pausing).await {
        Ok(result) if result.phase == Phase::Paused && result.epoch == initial.epoch => {
            json!({ "success": true, "deferred": false, "lifecycleEpoch": result.epoch })
        }
        _ => unavailable(),
    }
}

#[tauri::command]
pub fn resume_compressed_upload(window: WebviewWindow, compression_id: &str) -> Value {
    let Some(job) = window.state::<CompressedUploads>().job(compression_id) else {
        return unavailable();
    };
    let phase = job.phase.lock().unwrap();
    let requested = job.control.request_resume();
    if requested.phase.stopped() {
        return unavailable();
    }
    job.control.acknowledge_resume(requested.epoch, Ok(()));
    job.emit(*phase, "resumed", Value::Null);
    json!({ "success": true, "lifecycleEpoch": requested.epoch })
}

#[tauri::command]
pub fn cancel_compressed_upload(window: WebviewWindow, compression_id: &str) -> Value {
    if let Some(job) = window.state::<CompressedUploads>().job(compression_id) {
        job.control.stop(false);
        json!({ "success": true })
    } else {
        json!({ "success": true, "inactive": true })
    }
}

fn unavailable() -> Value {
    json!({ "success": false, "reason": "Compression is not active" })
}

async fn perform(
    uploads: &CompressedUploads,
    job: &Arc<Upload>,
    request: &Request,
    connection: &SftpConnection,
) -> Result<(), TransferError> {
    job.boundary().await?;
    let supported = tokio::select! {
        biased;
        cancelled = job.control.stopped() => return Err(cancelled),
        supported = uploads.supports_tar(&request.sftp_id, connection) => supported,
    };
    if !supported {
        return Err(failed("The server does not support compressed upload"));
    }
    let directory = if let Some(sftp) = &connection.sftp {
        let directory = sftp
            .canonicalize(request.target_path.as_str())
            .await
            .map_err(failed)?;
        path_text(&directory, false)
    } else {
        scp::realpath(&connection.ssh, &request.target_path, false)
            .await
            .map_err(failed)?
    };
    remote::validate(&directory, &request.folder_name).map_err(failed)?;
    let parent = request.folder_path.clone();
    let name = request.folder_name.clone();
    let compressing = job.clone();
    job.progress(0);
    let result = tauri::async_runtime::spawn_blocking(move || {
        let mut last_report = Instant::now();
        compress::create(&parent, &name, |bytes| {
            if !compressing.control.may_admit() {
                tauri::async_runtime::block_on(compressing.boundary())
                    .map_err(|_| io::Error::other("Upload cancelled"))?;
            }
            if last_report.elapsed() >= Duration::from_millis(175) {
                compressing.progress(share(30, bytes, compressing.total));
                last_report = Instant::now();
            }
            Ok(())
        })
    })
    .await
    .map_err(failed)?;
    job.boundary().await?;
    let (_temp, path, size) = result.map_err(failed)?;
    job.progress(30);
    *job.phase.lock().unwrap() = "uploading";
    job.boundary().await?;
    job.progress(30);
    let remote_archive = remote::archive_path(&directory, &request.folder_name, &job.id);
    let mut local = tokio::fs::File::open(path).await.map_err(failed)?;
    let uploaded = if let Some(sftp) = &connection.sftp {
        let remote_file = sftp
            .open_with_flags_and_attributes(
                remote_archive.as_str(),
                OpenFlags::WRITE | OpenFlags::CREATE | OpenFlags::EXCLUDE,
                FileAttributes {
                    permissions: Some(0o600),
                    ..Default::default()
                },
            )
            .await
            .map_err(failed)?;
        upload_archive(job, &mut local, remote_file, size).await
    } else {
        upload_scp_archive(job, connection, &mut local, &remote_archive, size).await?;
        Ok(())
    };
    let extracted = match uploaded {
        Ok(()) => {
            extract(
                uploads,
                job,
                request,
                connection,
                &directory,
                &remote_archive,
                size,
            )
            .await
        }
        Err(error) => Err(error),
    };
    // The extraction step also removes this file after either promotion or rollback.
    // Use SFTP as a fallback when exec could not start.
    if let Some(sftp) = &connection.sftp {
        let _ = timeout(
            Duration::from_secs(5),
            sftp.remove_file(SftpString::from(remote_archive)),
        )
        .await;
    } else if extracted.is_err() {
        let _ = scp::remove_file(&connection.ssh, &remote_archive, false).await;
    }
    extracted?;
    job.boundary().await?;
    job.progress(100);
    Ok(())
}

async fn upload_scp_archive(
    job: &Upload,
    connection: &SftpConnection,
    local: &mut tokio::fs::File,
    destination: &str,
    size: u64,
) -> Result<(), TransferError> {
    let stage = scp::UploadStage::reserve(&connection.ssh, destination, false, true)
        .await
        .map_err(failed)?;
    let result = async {
        let mut last = Instant::now();
        scp::wire::upload(
            &connection.ssh,
            &stage.path,
            false,
            local,
            (size, 0o600),
            |sent, total| {
                if sent == total || last.elapsed() >= Duration::from_millis(175) {
                    job.progress(30 + share(60, sent, total));
                    last = Instant::now();
                }
            },
            async {
                job.control.stopped().await;
            },
        )
        .await
        .map_err(failed)?
        .ok_or(TransferError::Cancelled)?;
        job.boundary().await?;
        stage.install(size, 0o600).await.map_err(failed)
    }
    .await;
    if result.is_err() {
        stage.cleanup().await;
    }
    result
}

async fn upload_archive(
    job: &Upload,
    local: &mut tokio::fs::File,
    mut remote: russh_sftp::client::fs::File,
    size: u64,
) -> Result<(), TransferError> {
    let result = async {
        let mut buffer = vec![0; 64 * 1024];
        let mut sent = 0;
        let mut last_report = Instant::now();
        loop {
            if job.control.snapshot().phase == Phase::Pausing {
                remote.flush().await.map_err(failed)?;
            }
            job.boundary().await?;
            let length = local.read(&mut buffer).await.map_err(failed)?;
            if length == 0 {
                break;
            }
            remote.write_all(&buffer[..length]).await.map_err(failed)?;
            sent += length as u64;
            if last_report.elapsed() >= Duration::from_millis(175) {
                job.progress(30 + share(60, sent, size));
                last_report = Instant::now();
            }
        }
        if sent != size {
            return Err(failed("The compressed archive changed during upload"));
        }
        remote.flush().await.map_err(failed)?;
        Ok(())
    }
    .await;
    let closed = remote.close().await.map_err(failed);
    result.and(closed)?;
    job.progress(90);
    Ok(())
}

async fn extract(
    uploads: &CompressedUploads,
    job: &Upload,
    request: &Request,
    connection: &SftpConnection,
    directory: &str,
    archive: &str,
    size: u64,
) -> Result<(), TransferError> {
    *job.phase.lock().unwrap() = "extracting";
    let final_path = remote::join(directory, &request.folder_name);
    let destination = uploads.destination(connection, final_path);
    let _guard = tokio::select! {
        biased;
        cancelled = job.control.stopped() => return Err(cancelled),
        guard = destination.lock() => guard,
    };
    job.boundary().await?;
    job.progress(90);
    let command = remote::extract_command(directory, &request.folder_name, archive);
    let limit = (60 + size.div_ceil(10 * 1024 * 1024).saturating_mul(30)).min(600);
    let finished = exec::run_cancellable(
        &connection.ssh,
        command,
        Duration::from_secs(limit),
        false,
        async {
            job.control.stopped().await;
        },
    )
    .await
    .map_err(failed)?;
    if finished.is_none() {
        return Err(TransferError::Cancelled);
    }
    job.boundary().await?;
    job.progress(95);
    Ok(())
}
