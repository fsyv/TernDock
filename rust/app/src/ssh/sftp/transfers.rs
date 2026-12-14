use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::digest::{Context, SHA256};
use russh_sftp::protocol::{FileAttributes, SftpString};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, SeekFrom};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{SftpConnection, SftpSessions, filename_encoding, message, missing, path_bytes};
pub mod compressed;
pub mod control;
pub mod packed;
mod relay;
mod scp_transfer;
pub mod same_host;
pub mod staging;
use control::{Control, Phase, ResumeStage};
use staging::{Stage, TransferReader, Writer, prefix_fingerprint, verify_fingerprint};

const TRANSFER_EVENT: &str = "netcatty:transfer:global";
const PENDING_CANCEL_TTL: Duration = Duration::from_secs(300);
const MAX_PENDING_CANCELS: usize = 4096;
type TransferKey = (String, String);

#[derive(Default)]
pub struct Transfers(Mutex<Registry>);

struct Registry {
    active: HashMap<TransferKey, ActiveTransfer>,
    cleaning: HashSet<String>,
    pending_cancels: VecDeque<(TransferKey, Instant)>,
    queue: VecDeque<QueuedTransfer>,
    resource_counts: HashMap<String, usize>,
    limit: usize,
}

impl Default for Registry {
    fn default() -> Self {
        Self {
            active: HashMap::new(),
            cleaning: HashSet::new(),
            pending_cancels: VecDeque::new(),
            queue: VecDeque::new(),
            resource_counts: HashMap::new(),
            limit: 2,
        }
    }
}

struct ActiveTransfer {
    control: Arc<Control>,
    resources: Vec<String>,
    pausable: bool,
}

struct QueuedTransfer {
    key: TransferKey,
    resources: Vec<String>,
    admit: oneshot::Sender<()>,
}

impl Registry {
    fn prune_cancels(&mut self) {
        while self
            .pending_cancels
            .front()
            .is_some_and(|(_, at)| at.elapsed() >= PENDING_CANCEL_TTL)
        {
            self.pending_cancels.pop_front();
        }
    }

    fn pump(&mut self) {
        while let Some(index) = self.queue.iter().position(|job| {
            self.active
                .get(&job.key)
                .is_some_and(|active| active.control.may_admit())
                && job.resources.iter().all(|resource| {
                    self.resource_counts
                        .get(resource)
                        .copied()
                        .unwrap_or_default()
                        < self.limit
                })
        }) {
            let job = self.queue.remove(index).unwrap();
            if job.admit.send(()).is_ok() {
                for resource in &job.resources {
                    *self.resource_counts.entry(resource.clone()).or_default() += 1;
                }
                let active = self.active.get_mut(&job.key).unwrap();
                active.control.admit();
                active.resources = job.resources;
            }
        }
    }

    fn finish(&mut self, key: &TransferKey) {
        self.queue.retain(|job| &job.key != key);
        if let Some(active) = self.active.remove(key) {
            for resource in &active.resources {
                if let Some(count) = self.resource_counts.get_mut(resource) {
                    *count -= 1;
                    if *count == 0 {
                        self.resource_counts.remove(resource);
                    }
                }
            }
        }
        self.pump();
    }
}

impl Transfers {
    fn start_auxiliary(&self, owner: &str, id: &str, epoch: u64) -> Result<Arc<Control>, String> {
        let key = (owner.to_owned(), id.to_owned());
        let mut registry = self.0.lock().map_err(message)?;
        if registry.active.keys().any(|(_, active_id)| active_id == id)
            || registry.cleaning.contains(id)
        {
            return Err("Transfer is already running".into());
        }
        let control = Arc::new(Control::new(false, false, epoch, 0));
        registry.prune_cancels();
        if let Some(index) = registry
            .pending_cancels
            .iter()
            .position(|(pending, _)| pending == &key)
        {
            registry.pending_cancels.remove(index);
            control.stop(false);
        }
        registry.active.insert(
            key,
            ActiveTransfer {
                control: control.clone(),
                pausable: false,
                resources: Vec::new(),
            },
        );
        Ok(control)
    }

    fn finish_auxiliary(&self, owner: &str, id: &str, control: &Control) {
        control.finish();
        self.0
            .lock()
            .unwrap()
            .finish(&(owner.to_owned(), id.to_owned()));
    }

    fn stop_window(&self, owner: &str) -> Vec<Arc<Control>> {
        let mut registry = self.0.lock().unwrap();
        let mut controls = Vec::new();
        for ((label, _), active) in &registry.active {
            if label == owner {
                active.control.stop(true);
                controls.push(active.control.clone());
            }
        }
        registry
            .pending_cancels
            .retain(|((label, _), _)| label != owner);
        controls
    }

    pub fn cancel_window(&self, owner: &str) {
        self.stop_window(owner);
    }

    pub async fn settle_window(&self, owner: &str) {
        let controls = self.stop_window(owner);
        let completed = async {
            for control in controls {
                control.wait_to_finish().await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(3), completed).await;
    }
}

#[derive(Clone, Default, Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum Endpoint {
    #[default]
    Local,
    Sftp,
}

#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Transfer {
    transfer_id: String,
    source_type: Endpoint,
    target_type: Endpoint,
    source_path: String,
    target_path: String,
    source_sftp_id: Option<String>,
    target_sftp_id: Option<String>,
    source_encoding: Option<String>,
    target_encoding: Option<String>,
    source_host_id: Option<String>,
    target_host_id: Option<String>,
    total_bytes: Option<u64>,
    lifecycle_epoch: Option<u64>,
    #[serde(default)]
    is_directory: bool,
    #[serde(default)]
    same_host: bool,
    parent_task_id: Option<String>,
    directory_entry_index: Option<u64>,
    directory_entry_identity: Option<Value>,
    checkpoint_bytes: Option<u64>,
    #[serde(default)]
    resumable: bool,
    source_fingerprint: Option<String>,
    resume_stage: Option<ResumeStage>,
    download_checkpoint_bytes: Option<u64>,
    upload_checkpoint_bytes: Option<u64>,
    global_concurrency: Option<usize>,
    #[serde(default)]
    skip_admission: bool,
    #[serde(skip)]
    scp: bool,
    #[serde(skip)]
    agent_session: Option<String>,
}

impl Transfer {
    #[cfg(any(windows, target_os = "macos"))]
    pub(super) fn agent_copy(
        transfer_id: String,
        sftp_id: String,
        request: &super::agent_transfer::Request,
        gb18030: bool,
    ) -> Self {
        let encoding = gb18030.then(|| "gb18030".to_owned());
        let mut transfer = if request.upload {
            Self {
                transfer_id,
                source_path: request.local_path.clone(),
                target_type: Endpoint::Sftp,
                target_sftp_id: Some(sftp_id),
                target_path: request.remote_path.clone(),
                target_encoding: encoding,
                target_host_id: Some(request.host_key.clone()),
                ..Self::default()
            }
        } else {
            let mut transfer = Self::download_for_editor(
                transfer_id, sftp_id, request.remote_path.clone(), request.local_path.clone(), encoding,
            );
            transfer.source_host_id = Some(request.host_key.clone());
            transfer
        };
        transfer.agent_session = Some(request.session_id.clone());
        transfer
    }

    pub(super) fn download_for_editor(
        transfer_id: String,
        sftp_id: String,
        remote_path: String,
        local_path: String,
        encoding: Option<String>,
    ) -> Self {
        Self {
            transfer_id,
            source_type: Endpoint::Sftp,
            source_sftp_id: Some(sftp_id),
            source_path: remote_path,
            source_encoding: encoding,
            target_path: local_path,
            ..Self::default()
        }
    }

    pub(super) fn upload_from_editor(
        transfer_id: String,
        sftp_id: String,
        local_path: String,
        remote_path: String,
        encoding: Option<String>,
        bytes: u64,
    ) -> Self {
        Self {
            transfer_id,
            source_path: local_path,
            target_type: Endpoint::Sftp,
            target_sftp_id: Some(sftp_id),
            target_path: remote_path,
            target_encoding: encoding,
            total_bytes: Some(bytes),
            ..Self::default()
        }
    }

    fn checkpoint(&self) -> u64 {
        self.checkpoint_bytes
            .unwrap_or_default()
            .max(self.download_checkpoint_bytes.unwrap_or_default())
            .max(self.upload_checkpoint_bytes.unwrap_or_default())
    }

    fn uses_relay(&self) -> bool {
        !self.scp
            && self.source_type == Endpoint::Sftp
            && self.target_type == Endpoint::Sftp
            && (self.resumable || (!self.same_host && self.source_sftp_id != self.target_sftp_id))
    }
    fn resource_keys(&self) -> Vec<String> {
        let mut keys = Vec::new();
        for (host, session) in [
            (&self.source_host_id, &self.source_sftp_id),
            (&self.target_host_id, &self.target_sftp_id),
        ] {
            let resource = host
                .as_ref()
                .filter(|value| !value.is_empty())
                .map(|id| format!("host:{id}"))
                .or_else(|| {
                    session
                        .as_ref()
                        .filter(|value| !value.is_empty())
                        .map(|id| format!("session:{id}"))
                });
            if let Some(resource) = resource
                && !keys.contains(&resource)
            {
                keys.push(resource);
            }
        }
        if keys.is_empty() {
            keys.push("local".into());
        }
        keys
    }

    fn event(&self, kind: &str, control: &Control) -> Value {
        let mut event = json!({
            "type": kind,
            "transferId": self.transfer_id,
            "direction": match (&self.source_type, &self.target_type) {
                (Endpoint::Local, Endpoint::Sftp) => "upload",
                (Endpoint::Sftp, Endpoint::Local) => "download",
                (Endpoint::Sftp, Endpoint::Sftp) => "remote-to-remote",
                (Endpoint::Local, Endpoint::Local) => "local-copy",
            },
            "fileName": self.target_path.rsplit(['/', '\\']).next().unwrap_or(&self.transfer_id),
            "sourcePath": self.source_path, "targetPath": self.target_path,
            "sourceHostId": self.source_host_id, "targetHostId": self.target_host_id,
            "totalBytes": self.total_bytes.unwrap_or_default(),
            "isDirectory": self.is_directory,
            "controlKind": "stream",
            "resumable": self.resumable,
            "pauseSupported": self.resumable,
            "pauseUnavailableReason": self.scp.then_some("Pause is unavailable for SCP transfers; cancel and retry from the beginning instead"),
            "lifecycleEpoch": self.lifecycle_epoch.unwrap_or_default(),
            "lifecycleState": if kind == "queued" { "queued" } else { "transferring" },
            "startedAt": clock_ms(),
            "parentTaskId": self.parent_task_id,
            "directoryEntryIndex": self.directory_entry_index,
            "directoryEntryIdentity": self.directory_entry_identity,
        });
        if let Some(session) = &self.agent_session {
            event["origin"] = json!("agent");
            event["background"] = json!(true);
            event["sessionId"] = json!(session);
        }
        control.snapshot().add_checkpoint(&mut event);
        event
    }
}

fn clock_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
}

#[tauri::command]
pub fn cancel_transfer(window: WebviewWindow, transfer_id: &str) -> Value {
    let packed_owner = window.state::<packed::PackedDownloads>().owner(transfer_id);
    let owner = packed_owner.as_deref().unwrap_or(window.label());
    let state = window.state::<Transfers>();
    let success = state.0.lock().is_ok_and(|mut registry| {
        if transfer_id.is_empty() {
            return false;
        }
        let key = (owner.into(), transfer_id.into());
        if let Some(transfer) = registry.active.get(&key) {
            transfer.control.stop(false);
        } else {
            registry.prune_cancels();
            registry.pending_cancels.retain(|(entry, _)| entry != &key);
            registry.pending_cancels.push_back((key, Instant::now()));
            if registry.pending_cancels.len() > MAX_PENDING_CANCELS {
                registry.pending_cancels.pop_front();
            }
        }
        true
    });
    json!({ "success": success })
}

#[tauri::command]
pub fn clear_pending_transfer_cancel(window: WebviewWindow, transfer_id: &str) -> Value {
    let state = window.state::<Transfers>();
    let mut registry = state.0.lock().unwrap();
    registry
        .pending_cancels
        .retain(|((owner, id), _)| owner != window.label() || id != transfer_id);
    json!({ "success": true })
}

#[tauri::command]
pub fn prioritize_transfer(window: WebviewWindow, transfer_id: &str) -> Value {
    let state = window.state::<Transfers>();
    let mut registry = state.0.lock().unwrap();
    let index = registry
        .queue
        .iter()
        .position(|job| job.key.0 == window.label() && job.key.1 == transfer_id);
    if let Some(index) = index {
        let job = registry.queue.remove(index).unwrap();
        registry.queue.push_front(job);
        registry.pump();
    }
    json!({ "success": index.is_some() })
}

#[tauri::command]
pub fn set_global_transfer_concurrency(window: WebviewWindow, limit: usize) -> Value {
    let state = window.state::<Transfers>();
    let mut registry = state.0.lock().unwrap();
    registry.limit = limit.clamp(1, 16);
    registry.pump();
    json!({ "success": true, "limit": registry.limit })
}

#[derive(Debug)]
enum TransferError {
    Cancelled,
    Suspended,
    Failed(String),
}

fn failed(error: impl std::fmt::Display) -> TransferError {
    TransferError::Failed(message(error))
}

// The renderer's directory lease can end before an individual file gets a
// queue slot. Pin both endpoints for the full lifetime of this transfer,
// including cancellation and duplicate-ID errors.
struct StreamLeases<'a> {
    sessions: &'a SftpSessions,
    owner: &'a str,
    ids: Vec<String>,
    token: String,
    scp: bool,
}

impl<'a> StreamLeases<'a> {
    fn acquire(
        sessions: &'a SftpSessions,
        owner: &'a str,
        transfer: &Transfer,
    ) -> Result<Self, String> {
        let mut ids = Vec::new();
        let mut scp = false;
        let mut connections = sessions.connections.lock().map_err(message)?;
        for (endpoint, id) in [
            (&transfer.source_type, transfer.source_sftp_id.as_deref()),
            (&transfer.target_type, transfer.target_sftp_id.as_deref()),
        ] {
            if *endpoint != Endpoint::Sftp {
                continue;
            }
            let id = id.ok_or("Missing SFTP session")?;
            let entry = connections
                .get(id)
                .filter(|entry| entry.connection.owner == owner)
                .ok_or("SFTP session not found")?;
            scp |= entry.connection.is_scp();
            if !ids.iter().any(|item| item == id) {
                ids.push(id.to_owned());
            }
        }
        // Validate all endpoints before modifying any lease.
        let token = format!("stream:{}", Uuid::new_v4());
        for id in &ids {
            connections.get_mut(id).unwrap().leases.insert(token.clone());
        }
        Ok(Self { sessions, owner, ids, token, scp })
    }
}

impl Drop for StreamLeases<'_> {
    fn drop(&mut self) {
        for id in &self.ids {
            if let Ok(Some(connection)) = self.sessions.release_lease(self.owner, id, &self.token)
                && let Ok(connection) = Arc::try_unwrap(connection)
            {
                tauri::async_runtime::spawn(async move { connection.close().await });
            }
        }
    }
}

#[tauri::command]
pub async fn start_transfer(
    window: WebviewWindow,
    transfer: Transfer,
) -> Result<Value, String> {
    start_transfer_authorized(window, transfer, || Ok(())).await
}

pub(super) async fn start_transfer_authorized(
    window: WebviewWindow,
    mut transfer: Transfer,
    authorize: impl FnOnce() -> Result<(), String>,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let sessions = window.state::<SftpSessions>();
    let leases = StreamLeases::acquire(&sessions, window.label(), &transfer);
    transfer.scp = leases.as_ref().is_ok_and(|lease| lease.scp);
    if transfer.scp {
        transfer.resumable = false;
    }
    let id = &transfer.transfer_id;
    if id.is_empty() {
        return Err("Missing transfer ID".into());
    }
    let key = (window.label().into(), id.clone());
    let control = Arc::new(Control::new(
        transfer.resumable,
        !transfer.skip_admission,
        transfer.lifecycle_epoch.unwrap_or_default(),
        transfer.checkpoint(),
    ));
    if transfer.uses_relay() {
        relay::initialize(&transfer, &control);
    }
    let state = window.state::<Transfers>();
    let waiting = {
        let mut registry = state.0.lock().map_err(message)?;
        if registry.active.keys().any(|(_, active_id)| active_id == id)
            || registry.cleaning.contains(id)
        {
            return Err("Transfer is already running".into());
        }
        registry.prune_cancels();
        if let Some(index) = registry
            .pending_cancels
            .iter()
            .position(|(pending, _)| pending == &key)
        {
            registry.pending_cancels.remove(index);
            control.stop(false);
        }
        registry.active.insert(
            key.clone(),
            ActiveTransfer {
                control: control.clone(),
                resources: Vec::new(),
                pausable: !transfer.scp,
            },
        );
        if transfer.skip_admission || control.snapshot().phase.stopped() {
            None
        } else {
            if let Some(limit) = transfer
                .global_concurrency
                .filter(|limit| (1..=16).contains(limit))
            {
                registry.limit = limit;
            }
            let (admit, wait) = oneshot::channel();
            registry.queue.push_back(QueuedTransfer {
                key: key.clone(),
                resources: transfer.resource_keys(),
                admit,
            });
            registry.pump();
            Some(wait)
        }
    };
    let result = async {
        if let Some(wait) = waiting {
            let _ = window.emit(TRANSFER_EVENT, transfer.event("queued", &control));
            tokio::select! {
                biased;
                result = control.stopped() => return Err(result),
                result = wait => result.map_err(failed)?,
            }
        }
        if control.snapshot().phase.stopped() {
            return Err(control.stopped().await);
        }
        leases.as_ref().map_err(failed)?;
        authorize().map_err(failed)?;
        let _ = window.emit(TRANSFER_EVENT, transfer.event("started", &control));
        run(&window, &transfer, &control).await
    }
    .await;
    let final_state = control.finish();
    let (event, mut reply) = match result {
        Ok(count) => (
            json!({ "type": "completed", "transferred": count, "totalBytes": count }),
            json!({ "transferId": id, "totalBytes": count }),
        ),
        Err(TransferError::Cancelled) => (
            json!({ "type": "cancelled" }),
            json!({ "transferId": id, "cancelled": true, "error": "Transfer cancelled" }),
        ),
        Err(TransferError::Suspended) => (
            json!({ "type": "paused", "lifecycleState": "paused", "checkpointBytes": final_state.checkpoint }),
            json!({ "transferId": id, "paused": true, "checkpointBytes": final_state.checkpoint }),
        ),
        Err(TransferError::Failed(error)) => (
            json!({ "type": "failed", "error": error, "checkpointBytes": final_state.checkpoint }),
            json!({ "transferId": id, "error": error, "checkpointBytes": final_state.checkpoint }),
        ),
    };
    let mut notification = event;
    notification["transferId"] = json!(id);
    notification["endedAt"] = json!(clock_ms());
    notification["parentTaskId"] = json!(transfer.parent_task_id);
    notification["lifecycleEpoch"] = json!(final_state.epoch);
    final_state.add_checkpoint(&mut notification);
    if reply.get("checkpointBytes").is_some() && final_state.stage != ResumeStage::Direct {
        final_state.add_checkpoint(&mut reply);
    }
    notification["directoryEntryIndex"] = json!(transfer.directory_entry_index);
    notification["directoryEntryIdentity"] = json!(transfer.directory_entry_identity);
    {
        let mut registry = state.0.lock().map_err(message)?;
        let _ = window.emit(TRANSFER_EVENT, notification);
        registry.finish(&key);
    }
    Ok(reply)
}

async fn run(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
) -> Result<u64, TransferError> {
    if transfer.is_directory {
        return Err(failed("Directory streaming has not been migrated"));
    }
    if !transfer.resumable && transfer.checkpoint() > 0 {
        return Err(failed("This transfer cannot resume from a checkpoint"));
    }
    let sessions = window.state::<SftpSessions>();
    let sources = transfer.source_sftp_id.as_deref();
    let destinations = transfer.target_sftp_id.as_deref();
    if transfer.source_type == transfer.target_type
        && sources == destinations
        && transfer.source_path == transfer.target_path
    {
        return Err(failed("Source and destination are the same file"));
    }
    let source = sources
        .map(|id| sessions.get(window.label(), id))
        .transpose()
        .map_err(failed)?;
    let target = destinations
        .map(|id| sessions.get(window.label(), id))
        .transpose()
        .map_err(failed)?;
    if transfer.scp {
        return scp_transfer::run(window, transfer, control, source.as_ref(), target.as_ref())
            .await;
    }
    if transfer.uses_relay() {
        let source = source.ok_or_else(|| failed("Missing source SFTP session"))?;
        let target = target.ok_or_else(|| failed("Missing destination SFTP session"))?;
        return relay::run(window, transfer, control, &source, target).await;
    }
    run_sftp(window, transfer, control, source, target).await
}

async fn run_sftp(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
    source: Option<Arc<SftpConnection>>,
    target: Option<Arc<SftpConnection>>,
) -> Result<u64, TransferError> {
    let input = open_source(transfer, source.as_deref()).await?;
    let stage = match transfer.target_type {
        Endpoint::Local => {
            let target = Path::new(&transfer.target_path);
            if transfer.source_type == Endpoint::Local
                && let (Ok(source), Ok(destination)) = (
                    tokio::fs::canonicalize(&transfer.source_path).await,
                    tokio::fs::canonicalize(target).await,
                )
                && source == destination
            {
                return Err(failed("Source and destination are the same file"));
            }
            Stage::local(transfer).await?
        }
        Endpoint::Sftp => {
            let target = target.ok_or_else(|| failed("Missing destination SFTP session"))?;
            Stage::remote(transfer, target).await?
        }
    };
    run_copy(window, transfer, control, input, stage, false).await
}

struct Input<'a> {
    reader: Box<dyn TransferReader>,
    guard: SourceGuard<'a>,
    total: Option<u64>,
    source_mtime: Option<u64>,
}

async fn open_source<'a>(
    transfer: &'a Transfer,
    source: Option<&'a SftpConnection>,
) -> Result<Input<'a>, TransferError> {
    let (reader, guard, total) = match transfer.source_type {
        Endpoint::Local => {
            let metadata = tokio::fs::metadata(&transfer.source_path)
                .await
                .map_err(failed)?;
            if !metadata.is_file() {
                return Err(failed("The transfer source is not a file"));
            }
            let file = File::open(&transfer.source_path).await.map_err(failed)?;
            let metadata = file.metadata().await.map_err(failed)?;
            if !metadata.is_file() {
                return Err(failed("The transfer source is not a file"));
            }
            let reader: Box<dyn TransferReader> = Box::new(file);
            (
                reader,
                SourceGuard::Local {
                    path: &transfer.source_path,
                    size: metadata.len(),
                    modified: metadata.modified().ok(),
                },
                Some(metadata.len()),
            )
        }
        Endpoint::Sftp => {
            let source = source.ok_or_else(|| failed("Missing source SFTP session"))?;
            let encoding =
                filename_encoding(transfer.source_encoding.as_deref()).map_err(failed)?;
            let path = path_bytes(&transfer.source_path, encoding.use_gb18030(&source.gb18030));
            let sftp = source.sftp().map_err(failed)?;
            let metadata = sftp.metadata(path.clone()).await.map_err(failed)?;
            if !metadata.is_regular() {
                return Err(failed("The transfer source is not a regular remote file"));
            }
            // A planned remote snapshot, including an empty one, has a fixed byte limit.
            let snapshot = transfer.total_bytes.or(metadata.size);
            if snapshot
                .zip(metadata.size)
                .is_some_and(|(planned, size)| size < planned)
            {
                return Err(failed(
                    "The transfer source shrank below the planned snapshot size",
                ));
            }
            let reader: Box<dyn TransferReader> = if snapshot == Some(0)
                && transfer.source_fingerprint.as_deref().is_none_or(|value| {
                    value.starts_with("sha256:p0:")
                        || value.strip_prefix("sha256:").is_some_and(|digest| {
                            let empty = ring::digest::digest(&SHA256, &[]);
                            digest.eq_ignore_ascii_case(&staging::hex_digest(empty.as_ref()))
                        })
                }) {
                Box::new(std::io::Cursor::new(&[][..]))
            } else {
                Box::new(sftp.open(path.clone()).await.map_err(failed)?)
            };
            (
                reader,
                SourceGuard::Remote {
                    connection: source,
                    path,
                    size: metadata.size,
                    modified: metadata.mtime,
                },
                snapshot,
            )
        }
    };

    Ok(Input {
        reader,
        source_mtime: guard.mtime(),
        guard,
        total,
    })
}

async fn run_copy(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
    input: Input<'_>,
    stage: Stage,
    relayed: bool,
) -> Result<u64, TransferError> {
    let Input {
        mut reader,
        guard: source_guard,
        total,
        source_mtime,
    } = input;
    if control.snapshot().phase.stopped() {
        return Err(control.stopped().await);
    }
    let (mut writer, offset, digest) =
        match stage.open(transfer, reader.as_mut(), total, control).await {
            Ok(staging) => staging,
            Err(error) => {
                if matches!(error, TransferError::Cancelled) {
                    stage.unlink().await;
                }
                return Err(error);
            }
        };
    let context = TransferContext {
        window,
        transfer,
        control,
        total,
        source_guard,
        relayed,
    };
    let copied = copy(&context, reader.as_mut(), &mut writer, offset, digest).await;
    if copied.is_ok()
        && let (Stage::Local { .. }, Writer::Local(file), Some(mtime)) =
            (&stage, &writer, source_mtime)
    {
        staging::preserve_local_mtime(file, mtime).await;
    }
    let closed = writer.close().await;
    let result = async {
        let written = copied?;
        closed?;
        stage.install(written, source_mtime).await?;
        Ok(written)
    }
    .await;
    if result.is_err() && (!transfer.resumable || matches!(result, Err(TransferError::Cancelled))) {
        stage.unlink().await;
    }
    result
}

fn sibling_stage(path: &str, suffix: &str) -> String {
    let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
    let name = format!(".netcatty-{}.{suffix}", Uuid::new_v4());
    if path.starts_with('/') || !directory.is_empty() {
        format!("{directory}/{name}")
    } else {
        name
    }
}

fn check_remote_destination(
    previous: Option<&FileAttributes>,
    current: Option<&FileAttributes>,
) -> Result<(), TransferError> {
    // Reads may change atime. Compare only attributes relevant to replacement.
    let identity = |attrs: &FileAttributes| {
        (
            attrs.size,
            attrs.mtime,
            attrs.permissions,
            attrs.uid,
            attrs.gid,
        )
    };
    if previous.map(identity) != current.map(identity) {
        return Err(failed("The remote destination changed during the transfer"));
    }
    Ok(())
}

async fn install_remote(
    target: &SftpConnection,
    destination: &str,
    gb18030: bool,
    stage: SftpString,
    final_path: SftpString,
    existing: Option<FileAttributes>,
) -> Result<(), TransferError> {
    let sftp = target.sftp().map_err(failed)?;
    // OpenSSH's POSIX rename replaces files unconditionally. Guard the common
    // path as well as the backup fallback, including a newly appeared file.
    let current = match sftp.symlink_metadata(final_path.clone()).await {
        Ok(attrs) => Some(attrs),
        Err(error) if missing(&error) => None,
        Err(error) => return Err(failed(error)),
    };
    check_remote_destination(existing.as_ref(), current.as_ref())?;
    if sftp
        .posix_rename(stage.clone(), final_path.clone())
        .await
        .map_err(failed)?
    {
        return Ok(());
    }
    let first_error = match sftp.rename(stage.clone(), final_path.clone()).await {
        Ok(()) => return Ok(()),
        Err(error) => error,
    };
    let Some(existing) = existing else {
        return Err(failed(first_error));
    };
    let current = sftp
        .symlink_metadata(final_path.clone())
        .await
        .map_err(failed)?;
    check_remote_destination(Some(&existing), Some(&current))?;
    let backup_name = sibling_stage(destination, "backup");
    let backup = path_bytes(&backup_name, gb18030);
    sftp.rename(final_path.clone(), backup.clone())
        .await
        .map_err(failed)?;
    if let Err(error) = sftp.rename(stage, final_path.clone()).await {
        return match sftp.rename(backup.clone(), final_path).await {
            Ok(()) => Err(failed(error)),
            Err(restore) => Err(failed(format!(
                "Could not install the transfer or restore the previous file. The previous file is saved at {backup_name}: {error}; {restore}"
            ))),
        };
    }
    let _ = sftp.remove_file(backup).await;
    Ok(())
}

struct TransferContext<'a> {
    window: &'a WebviewWindow,
    transfer: &'a Transfer,
    control: &'a Control,
    total: Option<u64>,
    source_guard: SourceGuard<'a>,
    relayed: bool,
}

impl TransferContext<'_> {
    fn progress(&self, transferred: u64, speed: f64) {
        let state = self.control.snapshot();
        if state.phase != Phase::Running {
            return;
        }
        let total = self.total.unwrap_or(transferred);
        let transferred = match state.stage {
            ResumeStage::Download => transferred / 2,
            ResumeStage::Upload => total / 2 + transferred / 2,
            ResumeStage::Direct if self.relayed => total / 2 + transferred.div_ceil(2),
            ResumeStage::Direct => transferred,
        };
        let mut event = json!({
                "type": "progress",
                "transferId": self.transfer.transfer_id,
                "transferred": transferred,
                "totalBytes": total,
                "speed": speed,
                "phase": "transferring",
                "resumable": self.transfer.resumable,
                "parentTaskId": self.transfer.parent_task_id,
                "directoryEntryIndex": self.transfer.directory_entry_index,
                "directoryEntryIdentity": self.transfer.directory_entry_identity,
                "lifecycleEpoch": state.epoch,
                "lifecycleState": "transferring",
        });
        state.add_checkpoint(&mut event);
        let _ = self.window.emit(TRANSFER_EVENT, event);
    }
}

enum SourceGuard<'a> {
    Local {
        path: &'a str,
        size: u64,
        modified: Option<SystemTime>,
    },
    Remote {
        connection: &'a SftpConnection,
        path: SftpString,
        size: Option<u64>,
        modified: Option<u32>,
    },
    Relay {
        file: &'a relay::RelayFile,
        size: u64,
        modified: Option<SystemTime>,
    },
}

impl SourceGuard<'_> {
    fn mtime(&self) -> Option<u64> {
        match self {
            Self::Local { modified, .. } => modified
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map(|elapsed| elapsed.as_secs()),
            Self::Remote { modified, .. } => modified.map(u64::from),
            Self::Relay { .. } => None,
        }
        .filter(|seconds| *seconds > 0)
    }

    async fn verify(&self) -> Result<bool, TransferError> {
        let (unchanged, grew) = match self {
            Self::Local {
                path,
                size,
                modified,
            } => {
                let current = tokio::fs::metadata(path).await.map_err(failed)?;
                (
                    current.is_file()
                        && current.len() == *size
                        && current.modified().ok() == *modified,
                    false,
                )
            }
            Self::Remote {
                connection,
                path,
                size,
                modified,
            } => {
                let current = connection
                    .sftp()
                    .map_err(failed)?
                    .metadata(path.clone())
                    .await
                    .map_err(failed)?;
                let grew = size
                    .zip(current.size)
                    .is_some_and(|(previous, now)| now > previous);
                (
                    current.is_regular()
                        && (grew || current.size == *size && current.mtime == *modified),
                    grew,
                )
            }
            Self::Relay {
                file,
                size,
                modified,
            } => {
                let current = file.read().await?.metadata().await.map_err(failed)?;
                (
                    current.len() == *size && current.modified().ok() == *modified,
                    false,
                )
            }
        };
        if unchanged {
            Ok(grew)
        } else {
            Err(failed("The transfer source changed since the checkpoint"))
        }
    }
}

async fn stream_boundary(
    context: &TransferContext<'_>,
    reader: &mut dyn TransferReader,
    writer: &mut Writer,
    transferred: u64,
    digest: &Context,
) -> Result<(), TransferError> {
    let control = context.control;
    loop {
        let state = control.snapshot();
        match state.phase {
            Phase::Running => return Ok(()),
            Phase::Pausing => {
                writer.sync().await?;
                control.checkpoint(transferred, prefix_fingerprint(digest, transferred));
                control.acknowledge_pause(state.epoch);
            }
            Phase::Paused => {
                control.phase_after(state.epoch, Phase::Paused).await?;
            }
            Phase::Resuming => {
                let verified = async {
                    context.source_guard.verify().await?;
                    if let Some(fingerprint) = &state.fingerprint {
                        verify_fingerprint(reader, fingerprint, None).await?;
                    }
                    reader
                        .seek(SeekFrom::Start(transferred))
                        .await
                        .map_err(failed)?;
                    Ok(())
                };
                tokio::select! {
                    biased;
                    error = control.stopped() => return Err(error),
                    changed = control.phase_after(state.epoch, Phase::Resuming) => {
                        changed?;
                        reader.seek(SeekFrom::Start(transferred)).await.map_err(failed)?;
                    }
                    result = verified => {
                        control.acknowledge_resume(state.epoch, result.map_err(|error| match error {
                            TransferError::Failed(reason) => reason,
                            _ => "Could not verify the source before resuming".into(),
                        }));
                    }
                }
            }
            Phase::Cancelled | Phase::Finished => return Err(TransferError::Cancelled),
            Phase::Suspended => return Err(TransferError::Suspended),
            Phase::Committing => return Err(failed("Transfer is already committing")),
        }
    }
}

async fn copy(
    context: &TransferContext<'_>,
    reader: &mut dyn TransferReader,
    writer: &mut Writer,
    offset: u64,
    mut digest: Context,
) -> Result<u64, TransferError> {
    let control = context.control;
    let started = Instant::now();
    let mut last_report = started;
    let mut transferred = offset;
    control.checkpoint(offset, prefix_fingerprint(&digest, offset));
    if context.transfer.checkpoint() > 0 || control.snapshot().stage != ResumeStage::Direct {
        context.progress(offset, 0.0);
    }
    let mut buffer = vec![0; 64 * 1024];
    loop {
        stream_boundary(context, reader, writer, transferred, &digest).await?;
        let chunk_size = if context.transfer.source_type == Endpoint::Sftp {
            context.total.map_or(buffer.len(), |total| {
                (total - transferred).min(buffer.len() as u64) as usize
            })
        } else {
            buffer.len()
        };
        if chunk_size == 0 {
            break;
        }
        let length = tokio::select! {
            biased;
            error = control.stopped() => return Err(error),
            result = reader.read(&mut buffer[..chunk_size]) => result.map_err(failed)?,
        };
        if length == 0 {
            break;
        }
        let next = transferred + length as u64;
        if context.total.is_some_and(|total| next > total) {
            return Err(failed("The transfer source grew during the transfer"));
        }
        tokio::select! {
            biased;
            error = control.stopped() => return Err(error),
            result = writer.write(&buffer[..length]) => result?,
        }
        transferred = next;
        digest.update(&buffer[..length]);
        if last_report.elapsed() >= Duration::from_millis(150) {
            if context.transfer.resumable {
                writer.sync().await?;
                control.checkpoint(transferred, prefix_fingerprint(&digest, transferred));
            }
            last_report = Instant::now();
            let speed = (transferred - offset) as f64 / started.elapsed().as_secs_f64();
            context.progress(transferred, speed);
        }
    }
    if context.total.is_some_and(|total| total != transferred) {
        return Err(failed("The transfer source shrank during the transfer"));
    }
    writer.sync().await?;
    if control.snapshot().stage == ResumeStage::Download {
        let fingerprint = format!(
            "sha256:p{transferred}:{}",
            staging::hex_digest(digest.clone().finish().as_ref())
        );
        control.checkpoint(transferred, Some(fingerprint));
    } else if context.transfer.resumable {
        control.checkpoint(transferred, prefix_fingerprint(&digest, transferred));
    }
    loop {
        stream_boundary(context, reader, writer, transferred, &digest).await?;
        if context.source_guard.verify().await?
            && let SourceGuard::Remote {
                connection, path, ..
            } = &context.source_guard
            && let Some(fingerprint) = prefix_fingerprint(&digest, transferred)
        {
            // Growth may also hide an in-place rewrite. Verify the written bytes against the current path.
            let verify = async {
                let mut current = connection
                    .sftp()
                    .map_err(failed)?
                    .open(path.clone())
                    .await
                    .map_err(failed)?;
                verify_fingerprint(&mut current, &fingerprint, None).await
            };
            tokio::select! {
                biased;
                error = control.stopped() => return Err(error),
                result = verify => result?,
            }
        }
        if control.snapshot().stage == ResumeStage::Download || control.try_commit() {
            return Ok(transferred);
        }
    }
}
