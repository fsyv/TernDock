use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::json;
use tauri::{Emitter, WebviewWindow};
use tokio::fs::{self, File};

use super::{
    Control, Endpoint, Input, SourceGuard, Stage, TRANSFER_EVENT, Transfer, TransferError, failed,
    filename_encoding, open_source, path_bytes, run_copy, staging::preserve_local_mtime,
};
use crate::ssh::sftp::{SftpConnection, scp};

struct Job<'a> {
    window: &'a WebviewWindow,
    transfer: &'a Transfer,
    control: &'a Control,
}

#[derive(Clone, Copy)]
enum Hop {
    Direct,
    Download,
    Upload,
}

impl Job<'_> {
    fn reporter(&self, hop: Hop) -> impl FnMut(u64, u64) + '_ {
        let start = Instant::now();
        let mut last: Option<Instant> = None;
        move |count, total| {
            let state = self.control.snapshot();
            if state.phase.stopped()
                || (count < total
                    && last.is_some_and(|at| at.elapsed() < Duration::from_millis(150)))
            {
                return;
            }
            last = Some(Instant::now());
            let visible = match hop {
                Hop::Direct => count,
                Hop::Download => count / 2,
                Hop::Upload => total / 2 + count.div_ceil(2),
            };
            let _ = self.window.emit(
                TRANSFER_EVENT,
                json!({
                    "type": "progress", "transferId": self.transfer.transfer_id,
                    "transferred": visible, "totalBytes": total,
                    "speed": count as f64 / start.elapsed().as_secs_f64().max(0.001),
                    "phase": "transferring", "resumable": false, "pauseSupported": false,
                    "lifecycleEpoch": state.epoch, "lifecycleState": "transferring",
                    "parentTaskId": self.transfer.parent_task_id,
                    "directoryEntryIndex": self.transfer.directory_entry_index,
                    "directoryEntryIdentity": self.transfer.directory_entry_identity,
                    "checkpointBytes": 0, "resumeStage": "direct",
                }),
            );
        }
    }

    async fn stopped(&self) {
        self.control.stopped().await;
    }

    async fn receive(
        &self,
        source: &SftpConnection,
        file: &mut File,
        hop: Hop,
    ) -> Result<(u64, Option<u64>), TransferError> {
        let encoding =
            filename_encoding(self.transfer.source_encoding.as_deref()).map_err(failed)?;
        let gb18030 = encoding.use_gb18030(&source.gb18030);
        let stat = scp::stat(&source.ssh, &self.transfer.source_path, gb18030, true);
        let source_mtime = tokio::select! {
            biased;
            _ = self.stopped() => return Err(TransferError::Cancelled),
            result = tokio::time::timeout(Duration::from_secs(15), stat) => result,
        }
        .ok()
        .and_then(Result::ok)
        .flatten()
        .map(|attrs| attrs.mtime)
        .filter(|mtime| *mtime > 0);
        let written = scp::wire::download(
            &source.ssh,
            &self.transfer.source_path,
            gb18030,
            file,
            None,
            self.reporter(hop),
            self.stopped(),
        )
        .await
        .map_err(failed)?
        .ok_or(TransferError::Cancelled)?;
        Ok((written, source_mtime))
    }

    async fn send(
        &self,
        target: &SftpConnection,
        mut input: Input<'_>,
        hop: Hop,
    ) -> Result<u64, TransferError> {
        let size = input
            .total
            .ok_or_else(|| failed("The server did not report the SCP upload size"))?;
        let encoding =
            filename_encoding(self.transfer.target_encoding.as_deref()).map_err(failed)?;
        let gb18030 = encoding.use_gb18030(&target.gb18030);
        let stage =
            scp::UploadStage::reserve(&target.ssh, &self.transfer.target_path, gb18030, false)
                .await
                .map_err(failed)?;
        let result = async {
            let sent = scp::wire::upload(
                &target.ssh,
                &stage.path,
                gb18030,
                &mut input.reader,
                (size, 0o600),
                self.reporter(hop),
                self.stopped(),
            )
            .await
            .map_err(failed)?
            .ok_or(TransferError::Cancelled)?;
            input.guard.verify().await?;
            if !self.control.try_commit() {
                return Err(TransferError::Cancelled);
            }
            if let Some(mtime) = input.source_mtime {
                stage.preserve_mtime(mtime).await;
            }
            stage.install(sent, 0o644).await.map_err(failed)?;
            Ok(sent)
        }
        .await;
        if result.is_err() {
            stage.cleanup().await;
        }
        result
    }
}

pub(super) async fn run(
    window: &WebviewWindow,
    transfer: &Transfer,
    control: &Control,
    source: Option<&Arc<SftpConnection>>,
    target: Option<&Arc<SftpConnection>>,
) -> Result<u64, TransferError> {
    let job = Job {
        window,
        transfer,
        control,
    };
    if let Some(source) = source.filter(|source| source.is_scp()) {
        if transfer.target_type == Endpoint::Local {
            return receive_local(&job, source).await;
        }
        let target = target.ok_or_else(|| failed("Missing destination file connection"))?;
        let temp = tempfile::Builder::new()
            .prefix("netcatty-scp-")
            .tempdir()
            .map_err(failed)?;
        let path = temp.path().join("relay");
        let mut file = File::create_new(&path).await.map_err(failed)?;
        let (_, source_mtime) = job.receive(source, &mut file, Hop::Download).await?;
        drop(file);

        let mut relayed = transfer.clone();
        relayed.source_path = path.to_string_lossy().into_owned();
        relayed.source_sftp_id = None;
        relayed.source_type = Endpoint::Local;
        let mut input = open_source(&relayed, None).await?;
        input.source_mtime = source_mtime;
        if target.is_scp() {
            return job.send(target, input, Hop::Upload).await;
        }
        let stage = Stage::remote(&relayed, Arc::clone(target)).await?;
        return run_copy(window, &relayed, control, input, stage, true).await;
    }

    let target = target
        .filter(|target| target.is_scp())
        .ok_or_else(|| failed("Missing destination SCP connection"))?;
    if transfer.source_type == Endpoint::Local {
        return job
            .send(target, open_source(transfer, None).await?, Hop::Direct)
            .await;
    }

    let source = source.ok_or_else(|| failed("Missing source file connection"))?;
    let sftp = source.sftp().map_err(failed)?;
    let encoding = filename_encoding(transfer.source_encoding.as_deref()).map_err(failed)?;
    let path = path_bytes(&transfer.source_path, encoding.use_gb18030(&source.gb18030));
    let metadata = sftp.metadata(path.clone()).await.map_err(failed)?;
    if !metadata.is_regular() {
        return Err(failed("The transfer source is not a regular remote file"));
    }
    if metadata.size.is_none() {
        return Err(failed("The server did not report the SCP upload size"));
    }
    let reader = Box::new(sftp.open(path.clone()).await.map_err(failed)?);
    let guard = SourceGuard::Remote {
        connection: source,
        path,
        size: metadata.size,
        modified: metadata.mtime,
    };
    let input = Input {
        reader,
        source_mtime: guard.mtime(),
        guard,
        total: metadata.size,
    };
    job.send(target, input, Hop::Direct).await
}

async fn receive_local(job: &Job<'_>, source: &SftpConnection) -> Result<u64, TransferError> {
    let stage = Stage::local(job.transfer).await?;
    let Stage::Local { at, .. } = &stage else {
        unreachable!("local download must use local staging");
    };
    let mut output = File::create_new(at).await.map_err(failed)?;
    let result = job.receive(source, &mut output, Hop::Direct).await;
    let result = async {
        let (written, source_mtime) = result?;
        output.sync_all().await.map_err(failed)?;
        if !job.control.try_commit() {
            return Err(TransferError::Cancelled);
        }
        if let Some(mtime) = source_mtime {
            preserve_local_mtime(&output, mtime).await;
        }
        drop(output);
        stage.install(written, None).await?;
        Ok(written)
    }
    .await;
    if result.is_err() {
        let _ = fs::remove_file(at).await;
    }
    result
}
