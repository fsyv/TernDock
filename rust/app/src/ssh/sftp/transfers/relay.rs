use std::io::{self, ErrorKind};
use std::sync::Arc;

use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, OpenOptions},
};
use tauri::{Manager, WebviewWindow};
use tokio::fs::File;

use super::{
    Control, Input, ResumeStage, SftpConnection, SourceGuard, Stage, Transfer, TransferError,
    failed, open_source, run_copy,
    staging::{stage_name, verify_fingerprint},
};
use crate::temp_dirs::TempDirs;

#[derive(Clone)]
pub(super) struct RelayFile {
    directory: Arc<Dir>,
    name: String,
}

impl RelayFile {
    pub(super) async fn in_temp(
        window: &WebviewWindow,
        id: &str,
        source: &str,
        target: &str,
        resumable: bool,
    ) -> Result<Self, TransferError> {
        let name = format!("relay-{}", stage_name(id, source, target, resumable));
        let window = window.clone();
        let directory = tokio::task::spawn_blocking(move || {
            window
                .state::<TempDirs>()
                .with_directory(|root| Dir::open_ambient_dir(root, ambient_authority()))
        })
        .await
        .map_err(failed)?
        .map_err(failed)?;
        Ok(Self {
            directory: Arc::new(directory),
            name,
        })
    }

    async fn open(&self, write: bool, resumable: bool) -> Result<File, io::Error> {
        let file = self.clone();
        tokio::task::spawn_blocking(move || {
            let mut options = OpenOptions::new();
            options.read(true).write(write).follow(FollowSymlinks::No);
            let handle = if write {
                options.create_new(true);
                match file.directory.open_with(&file.name, &options) {
                    Err(error) if error.kind() == ErrorKind::AlreadyExists && resumable => {
                        options.create_new(false);
                        file.directory.open_with(&file.name, &options)?
                    }
                    result => result?,
                }
            } else {
                file.directory.open_with(&file.name, &options)?
            };
            let metadata = handle.metadata()?;
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(io::Error::other(
                    "The transfer relay is not a private regular file",
                ));
            }
            Ok(File::from_std(handle.into_std()))
        })
        .await
        .map_err(io::Error::other)?
    }

    pub(super) async fn open_for_download(&self, resumable: bool) -> Result<File, TransferError> {
        self.open(true, resumable).await.map_err(failed)
    }

    pub(super) async fn read(&self) -> Result<File, TransferError> {
        self.open(false, false).await.map_err(failed)
    }

    pub(super) async fn unlink(&self) {
        let file = self.clone();
        let _ = tokio::task::spawn_blocking(move || file.directory.remove_file(&file.name)).await;
    }
}

pub(super) fn initialize(transfer: &Transfer, control: &Control) {
    let claimed = transfer.checkpoint_bytes.unwrap_or_default();
    let (stage, downloaded, uploaded) = match transfer.resume_stage.unwrap_or_default() {
        ResumeStage::Direct => (
            ResumeStage::Download,
            transfer.download_checkpoint_bytes.unwrap_or_default(),
            transfer.upload_checkpoint_bytes.unwrap_or(claimed),
        ),
        ResumeStage::Download => (
            ResumeStage::Download,
            transfer.download_checkpoint_bytes.unwrap_or(claimed),
            transfer.upload_checkpoint_bytes.unwrap_or_default(),
        ),
        ResumeStage::Upload => (
            ResumeStage::Upload,
            transfer
                .download_checkpoint_bytes
                .or(transfer.total_bytes)
                .unwrap_or_default(),
            transfer.upload_checkpoint_bytes.unwrap_or(claimed),
        ),
    };
    control.relay_stage(
        stage,
        downloaded,
        uploaded,
        transfer.source_fingerprint.clone(),
    );
}

pub(super) async fn run(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
    source: &SftpConnection,
    target: Arc<SftpConnection>,
) -> Result<u64, TransferError> {
    let relay = RelayFile::in_temp(
        window,
        &transfer.transfer_id,
        &transfer.source_path,
        &transfer.target_path,
        transfer.resumable,
    )
    .await?;
    let result = copy_between_hosts(window, transfer, control, source, target, &relay).await;
    if result.is_ok() || !transfer.resumable || matches!(result, Err(TransferError::Cancelled)) {
        relay.unlink().await;
    }
    result
}

async fn copy_between_hosts(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
    source: &SftpConnection,
    target: Arc<SftpConnection>,
    relay: &RelayFile,
) -> Result<u64, TransferError> {
    let saved = control.snapshot();
    let mut leg = transfer.clone();
    leg.download_checkpoint_bytes = None;
    leg.upload_checkpoint_bytes = None;

    // A retry may keep only the remote destination's partial upload. Rebuild
    // a missing local relay before using that remote checkpoint.
    let mut relay_input = None;
    if saved.stage == ResumeStage::Upload
        && transfer
            .total_bytes
            .is_none_or(|total| total == saved.downloaded)
        && let Some(fingerprint) = &saved.fingerprint
        && covers_relay(fingerprint, saved.downloaded)
    {
        match relay.open(false, false).await {
            Ok(file) if file.metadata().await.map_err(failed)?.len() == saved.downloaded => {
                let mut remote = open_source(transfer, Some(source)).await?;
                tokio::select! {
                    biased;
                    cancelled = control.stopped() => return Err(cancelled),
                    verified = verify_fingerprint(remote.reader.as_mut(), fingerprint, Some(saved.downloaded)) => verified?,
                }
                relay_input = Some(file);
            }
            Ok(_) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
    }

    let file = if let Some(file) = relay_input {
        file
    } else {
        control.relay_stage(
            ResumeStage::Download,
            saved.downloaded,
            saved.uploaded,
            saved.fingerprint.clone(),
        );
        leg.checkpoint_bytes = Some(saved.downloaded);
        let input = open_source(&leg, Some(source)).await?;
        let size = run_copy(
            window,
            &leg,
            control,
            input,
            Stage::Relay(relay.clone()),
            false,
        )
        .await?;
        let digest = control.snapshot().fingerprint;
        control.relay_stage(ResumeStage::Upload, size, saved.uploaded, digest);
        relay.read().await?
    };

    let metadata = file.metadata().await.map_err(failed)?;
    let current = control.snapshot();
    leg.checkpoint_bytes = Some(current.uploaded);
    leg.source_fingerprint = current.fingerprint;
    let input = Input {
        reader: Box::new(file),
        guard: SourceGuard::Relay {
            file: relay,
            size: metadata.len(),
            modified: metadata.modified().ok(),
        },
        total: Some(metadata.len()),
    };
    let stage = Stage::remote(&leg, target).await?;
    run_copy(window, &leg, control, input, stage, false).await
}

fn covers_relay(fingerprint: &str, size: u64) -> bool {
    let Some(value) = fingerprint.strip_prefix("sha256:") else {
        return false;
    };
    let value = if let Some(prefix) = value.strip_prefix('p') {
        match prefix.split_once(':') {
            Some((length, digest)) if length.parse() == Ok(size) => digest,
            _ => return false,
        }
    } else {
        value
    };
    value.len() == 64 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}
