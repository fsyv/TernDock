use std::fs::FileTimes;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use ring::digest::{Context, SHA256};
use russh_sftp::client::fs::File as RemoteFile;
use russh_sftp::protocol::{FileAttributes, OpenFlags, SftpString};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::fs::{self, File, OpenOptions};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWriteExt, SeekFrom};
use uuid::Uuid;

use super::{
    SftpConnection, SftpSessions, Transfer, TransferError, Transfers, control::Control, failed,
    filename_encoding, install_remote, message, missing, path_bytes, relay::RelayFile,
};

pub(super) trait TransferReader: AsyncRead + AsyncSeek + Unpin + Send {}
impl<T: AsyncRead + AsyncSeek + Unpin + Send> TransferReader for T {}

const MTIME_TIMEOUT: Duration = Duration::from_secs(15);

pub(super) async fn preserve_local_mtime(file: &File, mtime: u64) {
    let Some(time) = UNIX_EPOCH.checked_add(Duration::from_secs(mtime)) else {
        return;
    };
    let _ = tokio::time::timeout(MTIME_TIMEOUT, async {
        let file = file.try_clone().await?.into_std().await;
        let times = FileTimes::new().set_accessed(time).set_modified(time);
        tokio::task::spawn_blocking(move || file.set_times(times))
            .await
            .map_err(io::Error::other)?
    })
    .await;
}

pub(super) enum Writer {
    Local(File),
    Remote(Box<RemoteFile>),
}

impl Writer {
    pub(super) async fn write(&mut self, bytes: &[u8]) -> Result<(), TransferError> {
        match self {
            Self::Local(file) => file.write_all(bytes).await,
            Self::Remote(file) => file.write_all(bytes).await,
        }
        .map_err(failed)
    }

    pub(super) async fn sync(&mut self) -> Result<(), TransferError> {
        match self {
            Self::Local(file) => {
                file.flush().await.map_err(failed)?;
                file.sync_all().await.map_err(failed)
            }
            Self::Remote(file) => {
                file.flush().await.map_err(failed)?;
                file.sync_all().await.map_err(failed)
            }
        }
    }

    async fn align(&mut self, offset: u64, previous: u64) -> Result<(), TransferError> {
        match self {
            Self::Local(file) => {
                if previous != offset {
                    file.set_len(offset).await.map_err(failed)?;
                }
                file.seek(SeekFrom::Start(offset)).await.map_err(failed)?;
            }
            Self::Remote(file) => {
                if previous != offset {
                    file.set_metadata(FileAttributes {
                        size: Some(offset),
                        ..Default::default()
                    })
                    .await
                    .map_err(failed)?;
                }
                file.seek(SeekFrom::Start(offset)).await.map_err(failed)?;
            }
        }
        Ok(())
    }

    pub(super) async fn close(self) -> Result<(), TransferError> {
        match self {
            Self::Remote(file) => file.close().await.map_err(failed),
            Self::Local(_) => Ok(()),
        }
    }
}

pub(super) enum Stage {
    Local {
        at: PathBuf,
        target: PathBuf,
        existing: Option<std::fs::Metadata>,
    },
    Relay(RelayFile),
    Remote {
        at: SftpString,
        target: SftpString,
        logical: String,
        connection: Arc<SftpConnection>,
        gb18030: bool,
        existing: Option<FileAttributes>,
    },
}

pub(super) fn stage_name(id: &str, source: &str, target: &str, reusable: bool) -> String {
    if reusable {
        let mut hash = Context::new(&SHA256);
        for value in [id, source, target] {
            hash.update(&(value.len() as u64).to_le_bytes());
            hash.update(value.as_bytes());
        }
        let hex = hex_digest(hash.finish().as_ref());
        format!(".netcatty-{hex}.part")
    } else {
        format!(".netcatty-{}.part", Uuid::new_v4())
    }
}

pub(super) fn hex_digest(data: &[u8]) -> String {
    use std::fmt::Write;
    data.iter()
        .fold(String::with_capacity(data.len() * 2), |mut hex, byte| {
            write!(hex, "{byte:02x}").unwrap();
            hex
        })
}

pub(super) fn prefix_fingerprint(hash: &Context, offset: u64) -> Option<String> {
    (offset > 0).then(|| {
        format!(
            "sha256:p{offset}:{}",
            hex_digest(hash.clone().finish().as_ref())
        )
    })
}

fn remote_stage_path(path: &str, name: &str) -> String {
    path.rsplit_once('/').map_or_else(
        || name.into(),
        |(directory, _)| format!("{directory}/{name}"),
    )
}

pub(super) async fn verify_fingerprint(
    reader: &mut dyn TransferReader,
    previous: &str,
    legacy_prefix: Option<u64>,
) -> Result<(), TransferError> {
    let (length, expected) = if let Some(value) = previous.strip_prefix("sha256:p") {
        let (length, expected) = value
            .split_once(':')
            .ok_or_else(|| failed("Invalid transfer fingerprint"))?;
        (Some(length.parse::<u64>().map_err(failed)?), expected)
    } else if let Some(value) = previous.strip_prefix("sha256:") {
        (None, value)
    } else {
        // A previous host might have stored only filesystem metadata. Verify
        // the actual resumed prefix against the destination in that case.
        return Ok(());
    };
    // Electron first compares a legacy digest with the planned snapshot, then
    // tries the complete remote file for older tasks whose digest covered it.
    if length.is_none()
        && legacy_prefix.is_some()
        && fingerprint_matches(reader, legacy_prefix, expected).await?
    {
        return Ok(());
    }
    if fingerprint_matches(reader, length, expected).await? {
        Ok(())
    } else {
        Err(failed("The transfer source changed since the checkpoint"))
    }
}

async fn fingerprint_matches(
    reader: &mut dyn TransferReader,
    length: Option<u64>,
    expected: &str,
) -> Result<bool, TransferError> {
    let mut digest = Context::new(&SHA256);
    reader.seek(SeekFrom::Start(0)).await.map_err(failed)?;
    let mut input = reader.take(length.unwrap_or(u64::MAX));
    let mut buffer = vec![0; 64 * 1024];
    let mut read = 0;
    loop {
        let size = input.read(&mut buffer).await.map_err(failed)?;
        if size == 0 {
            break;
        }
        digest.update(&buffer[..size]);
        read += size as u64;
    }
    reader.seek(SeekFrom::Start(0)).await.map_err(failed)?;
    Ok(length.is_none_or(|length| length == read)
        && hex_digest(digest.finish().as_ref()).eq_ignore_ascii_case(expected))
}

async fn verify_staged_prefix(
    source: &mut dyn TransferReader,
    stage: &mut dyn TransferReader,
    mut remaining: u64,
    digest: &mut Context,
) -> Result<(), TransferError> {
    let mut old = vec![0; 64 * 1024];
    let mut current = vec![0; 64 * 1024];
    while remaining > 0 {
        let size = remaining.min(current.len() as u64) as usize;
        source
            .read_exact(&mut current[..size])
            .await
            .map_err(failed)?;
        stage.read_exact(&mut old[..size]).await.map_err(failed)?;
        if current[..size] != old[..size] {
            return Err(failed(
                "The existing transfer checkpoint does not match the source",
            ));
        }
        digest.update(&current[..size]);
        remaining -= size as u64;
    }
    Ok(())
}

async fn resume_local_stage(
    mut file: File,
    maximum: u64,
    control: &Control,
    source: &mut dyn TransferReader,
    digest: &mut Context,
) -> Result<(Writer, u64, u64), TransferError> {
    let size = file.metadata().await.map_err(failed)?.len();
    let offset = size.min(maximum);
    if offset > 0 {
        tokio::select! {
            biased;
            error = control.stopped() => return Err(error),
            verified = verify_staged_prefix(source, &mut file, offset, digest) => verified?,
        }
    }
    Ok((Writer::Local(file), size, offset))
}

async fn local_destination(path: &Path) -> Result<Option<std::fs::Metadata>, TransferError> {
    match fs::symlink_metadata(path).await {
        Ok(info) if info.is_file() || info.is_symlink() => Ok(Some(info)),
        Ok(_) => Err(failed("The transfer destination must be a file")),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(failed(error)),
    }
}

impl Stage {
    pub(super) async fn local(transfer: &Transfer) -> Result<Self, TransferError> {
        let target = PathBuf::from(&transfer.target_path);
        if target.file_name().is_none() {
            return Err(failed("The transfer destination must be a file"));
        }
        let at = target.with_file_name(stage_name(
            &transfer.transfer_id,
            &transfer.source_path,
            &transfer.target_path,
            transfer.resumable,
        ));
        let existing = local_destination(&target).await?;
        Ok(Self::Local {
            at,
            target,
            existing,
        })
    }

    pub(super) async fn remote(
        transfer: &Transfer,
        connection: Arc<SftpConnection>,
    ) -> Result<Self, TransferError> {
        let gb18030 = filename_encoding(transfer.target_encoding.as_deref())
            .map_err(failed)?
            .use_gb18030(&connection.gb18030);
        let target = path_bytes(&transfer.target_path, gb18030);
        let existing = match connection
            .sftp()
            .map_err(failed)?
            .symlink_metadata(target.clone())
            .await
        {
            Ok(info) if info.is_regular() || info.is_symlink() => Some(info),
            Ok(_) => return Err(failed("The remote destination is not a file")),
            Err(error) if missing(&error) => None,
            Err(error) => return Err(failed(error)),
        };
        let name = stage_name(
            &transfer.transfer_id,
            &transfer.source_path,
            &transfer.target_path,
            transfer.resumable,
        );
        let logical = transfer.target_path.clone();
        let at = path_bytes(&remote_stage_path(&logical, &name), gb18030);
        Ok(Self::Remote {
            at,
            target,
            logical,
            connection,
            gb18030,
            existing,
        })
    }

    pub(super) async fn open(
        &self,
        transfer: &Transfer,
        source: &mut dyn TransferReader,
        total: Option<u64>,
        control: &Control,
    ) -> Result<(Writer, u64, Context), TransferError> {
        let mut digest = Context::new(&SHA256);
        if let Some(fingerprint) = &transfer.source_fingerprint {
            let legacy_prefix = if transfer.source_type == super::Endpoint::Sftp {
                total
            } else {
                None
            };
            tokio::select! {
                biased;
                error = control.stopped() => return Err(error),
                verified = verify_fingerprint(source, fingerprint, legacy_prefix) => verified?,
            }
        }
        let maximum = transfer.checkpoint().min(total.unwrap_or(u64::MAX));
        // An SFTP OPEN creates the stage on the server. Wait for confirmation
        // even under cancellation so a late response cannot leave a file behind.
        let (mut writer, size, offset) = match self {
            Self::Local { at, .. } => {
                let existing = match fs::symlink_metadata(at).await {
                    Ok(info) if transfer.resumable && info.is_file() => Some(info),
                    Ok(_) => return Err(failed("The local staging path is already in use")),
                    Err(error) if error.kind() == ErrorKind::NotFound => None,
                    Err(error) => return Err(failed(error)),
                };
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(existing.is_none())
                    .open(at)
                    .await
                    .map_err(failed)?;
                resume_local_stage(file, maximum, control, source, &mut digest).await?
            }
            Self::Relay(relay) => {
                let file = relay.open_for_download(transfer.resumable).await?;
                resume_local_stage(file, maximum, control, source, &mut digest).await?
            }
            Self::Remote { at, connection, .. } => {
                let sftp = connection.sftp().map_err(failed)?;
                let existing = match sftp.symlink_metadata(at.clone()).await {
                    Ok(info) if transfer.resumable && info.is_regular() => Some(info),
                    Ok(_) => return Err(failed("The remote staging path is already in use")),
                    Err(error) if missing(&error) => None,
                    Err(error) => return Err(failed(error)),
                };
                let flags = OpenFlags::WRITE
                    | if existing.is_some() {
                        OpenFlags::READ
                    } else {
                        OpenFlags::CREATE | OpenFlags::EXCLUDE
                    };
                let mut file = sftp
                    .open_with_flags(at.clone(), flags)
                    .await
                    .map_err(failed)?;
                let size = existing.and_then(|info| info.size).unwrap_or_default();
                let offset = size.min(maximum);
                if offset > 0 {
                    let verified = tokio::select! {
                        biased;
                        error = control.stopped() => Err(error),
                        result = verify_staged_prefix(source, &mut file, offset, &mut digest) => result,
                    };
                    if let Err(error) = verified {
                        let _ = file.close().await;
                        return Err(error);
                    }
                }
                (Writer::Remote(Box::new(file)), size, offset)
            }
        };
        writer.align(offset, size).await?;
        Ok((writer, offset, digest))
    }

    pub(super) async fn install(
        &self,
        written: u64,
        source_mtime: Option<u64>,
    ) -> Result<(), TransferError> {
        match self {
            Self::Relay(_) => Ok(()),
            Self::Local {
                at,
                target,
                existing,
            } => {
                let current = local_destination(target).await?;
                let identity = |info: &std::fs::Metadata| {
                    (
                        info.file_type(),
                        info.len(),
                        info.created().ok(),
                        info.modified().ok(),
                        info.permissions(),
                    )
                };
                if existing.as_ref().map(identity) != current.as_ref().map(identity) {
                    return Err(failed("The local destination changed during the transfer"));
                }
                if let Some(previous) = current
                    && previous.is_file()
                {
                    fs::set_permissions(at, previous.permissions())
                        .await
                        .map_err(failed)?;
                }
                fs::rename(at, target).await.map_err(failed)
            }
            Self::Remote {
                at,
                target,
                logical,
                connection,
                gb18030,
                existing,
            } => {
                let sftp = connection.sftp().map_err(failed)?;
                let attrs = sftp.symlink_metadata(at.clone()).await.map_err(failed)?;
                if attrs.is_symlink() {
                    return Err(failed("The remote staging path changed during the transfer"));
                }
                if attrs.size != Some(written) {
                    return Err(failed("Written remote file has an unexpected size"));
                }
                if let Some(mtime) = source_mtime.and_then(|seconds| u32::try_from(seconds).ok()) {
                    let update = sftp.set_metadata(
                        at.clone(),
                        FileAttributes {
                            atime: Some(mtime),
                            mtime: Some(mtime),
                            ..Default::default()
                        },
                    );
                    let _ = tokio::time::timeout(MTIME_TIMEOUT, update).await;
                }
                if let Some(previous) = existing.as_ref().filter(|info| info.is_regular())
                    && let Some(mut permissions) = previous.permissions
                {
                    // SFTP v3 sends uid and gid together. Restore them on the
                    // staged file before chmod, since chown may clear mode bits.
                    if let Some((uid, gid)) = previous.uid.zip(previous.gid)
                        && (attrs.uid != Some(uid) || attrs.gid != Some(gid))
                    {
                        let owner = FileAttributes {
                            uid: Some(uid),
                            gid: Some(gid),
                            ..Default::default()
                        };
                        if sftp.set_metadata(at.clone(), owner).await.is_err() {
                            // Unprivileged uploads may not chown. Never copy
                            // setuid/setgid to a different owner or group.
                            permissions &= !0o6000;
                        }
                    }
                    let _ = sftp
                        .set_metadata(
                            at.clone(),
                            FileAttributes {
                                permissions: Some(permissions & 0o7777),
                                ..Default::default()
                            },
                        )
                        .await;
                }
                install_remote(
                    connection,
                    logical,
                    *gb18030,
                    at.clone(),
                    target.clone(),
                    existing.clone(),
                )
                .await
            }
        }
    }

    pub(super) async fn unlink(&self) {
        match self {
            Self::Relay(relay) => relay.unlink().await,
            Self::Local { at, .. } => {
                let _ = fs::remove_file(at).await;
            }
            Self::Remote { at, connection, .. } => {
                if let Some(sftp) = &connection.sftp {
                    let _ = sftp.remove_file(at.clone()).await;
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cleanup {
    transfer_id: String,
    source_path: String,
    target_path: String,
    target_sftp_id: Option<String>,
    target_encoding: Option<String>,
}

struct CleanupGuard<'a> {
    transfers: &'a Transfers,
    id: &'a str,
}

impl Drop for CleanupGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut registry) = self.transfers.0.lock() {
            registry.cleaning.remove(self.id);
        }
    }
}

#[tauri::command]
pub async fn cleanup_transfer_artifacts(
    window: WebviewWindow,
    payload: Cleanup,
) -> Result<Value, String> {
    if payload.transfer_id.is_empty() {
        return Err("Missing transfer ID".into());
    }
    let state = window.state::<Transfers>();
    let _cleanup = {
        let mut registry = state.0.lock().map_err(message)?;
        if registry
            .active
            .keys()
            .any(|(_, id)| id == &payload.transfer_id)
            || !registry.cleaning.insert(payload.transfer_id.clone())
        {
            return Ok(json!({ "success": false, "reason": "Transfer is still active" }));
        }
        CleanupGuard {
            transfers: &state,
            id: &payload.transfer_id,
        }
    };
    if let Ok(relay) = RelayFile::in_temp(
        &window,
        &payload.transfer_id,
        &payload.source_path,
        &payload.target_path,
        true,
    )
    .await
    {
        relay.unlink().await;
    }
    let name = stage_name(
        &payload.transfer_id,
        &payload.source_path,
        &payload.target_path,
        true,
    );
    if let Some(id) = payload.target_sftp_id {
        let connection = window.state::<SftpSessions>().get(window.label(), &id)?;
        let gb18030 =
            filename_encoding(payload.target_encoding.as_deref())?.use_gb18030(&connection.gb18030);
        let stage = remote_stage_path(&payload.target_path, &name);
        if connection.is_scp() {
            super::super::scp::remove_file(&connection.ssh, &stage, gb18030).await?;
            return Ok(json!({ "success": true }));
        }
        let at = path_bytes(&stage, gb18030);
        match connection.sftp()?.remove_file(at).await {
            Ok(()) => {}
            Err(error) if missing(&error) => {}
            Err(error) => return Err(error.to_string()),
        }
    } else {
        let at = Path::new(&payload.target_path).with_file_name(name);
        match fs::remove_file(at).await {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
    }
    Ok(json!({ "success": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_commit_rejects_creation_removal_or_edits_but_allows_reads() {
        use super::super::check_remote_destination;
        let before = FileAttributes {
            size: Some(13),
            mtime: Some(45),
            atime: Some(46),
            permissions: Some(0o100644),
            ..Default::default()
        };
        let mut current = before.clone();
        current.atime = Some(90);
        assert!(check_remote_destination(None, None).is_ok());
        assert!(check_remote_destination(Some(&before), Some(&current)).is_ok());
        assert!(check_remote_destination(Some(&before), None).is_err());
        assert!(check_remote_destination(None, Some(&current)).is_err());
        current.mtime = Some(91);
        assert!(check_remote_destination(Some(&before), Some(&current)).is_err());
        current.mtime = before.mtime;
        current.permissions = Some(0o120777);
        assert!(check_remote_destination(Some(&before), Some(&current)).is_err());
    }

    #[tokio::test]
    async fn local_commit_preserves_intervening_edits_and_new_files() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("target.bin");
        let transfer: Transfer = serde_json::from_value(json!({
            "transferId": "changed-target",
            "sourceType": "sftp", "targetType": "local",
            "sourcePath": "/source.bin", "targetPath": path,
        }))
        .unwrap();
        for original in [None, Some(b"old")] {
            if let Some(contents) = original {
                fs::write(&path, contents).await.unwrap();
            }
            let stage = Stage::local(&transfer).await.unwrap();
            let Stage::Local { at, .. } = &stage else {
                unreachable!()
            };
            fs::write(at, b"downloaded").await.unwrap();
            fs::write(&path, b"somebody else's updates").await.unwrap();
            assert!(matches!(
                stage.install(10, None).await,
                Err(TransferError::Failed(_))
            ));
            assert_eq!(fs::read(&path).await.unwrap(), b"somebody else's updates");
            assert_eq!(fs::read(at).await.unwrap(), b"downloaded");
            stage.unlink().await;
        }
    }

    #[tokio::test]
    async fn reopens_local_stage_at_the_last_verified_offset() {
        let root = tempfile::tempdir().unwrap();
        let source_path = root.path().join("source.bin");
        let target_path = root.path().join("target.bin");
        let source_contents = b"verified bytes with a trailing section";
        fs::write(&source_path, source_contents).await.unwrap();
        fs::write(&target_path, b"previous destination")
            .await
            .unwrap();
        let transfer: Transfer = serde_json::from_value(json!({
            "transferId": "restart-fixture",
            "sourceType": "local", "targetType": "local",
            "sourcePath": source_path, "targetPath": target_path,
            "checkpointBytes": 14, "resumable": true,
        }))
        .unwrap();
        let stage = Stage::local(&transfer).await.unwrap();
        let Stage::Local { at, .. } = &stage else {
            unreachable!()
        };
        let fixture = [&source_contents[..14], b"late writes from the previous run"].concat();
        fs::write(at, fixture).await.unwrap();
        let control = Control::new(true, false, 1, 14);
        let mut reader = File::open(&source_path).await.unwrap();
        let total = source_contents.len() as u64;
        let (mut writer, offset, digest) = stage
            .open(&transfer, &mut reader, Some(total), &control)
            .await
            .unwrap();
        assert_eq!(offset, 14);
        assert_eq!(fs::metadata(at).await.unwrap().len(), offset);
        let fingerprint = prefix_fingerprint(&digest, offset).unwrap();
        assert!(fingerprint.starts_with("sha256:p14:"));
        assert_eq!(
            fs::read(&target_path).await.unwrap(),
            b"previous destination"
        );
        let mut tail = Vec::new();
        reader.read_to_end(&mut tail).await.unwrap();
        writer.write(&tail).await.unwrap();
        writer.sync().await.unwrap();
        writer.close().await.unwrap();
        stage.install(total, None).await.unwrap();
        assert_eq!(fs::read(&target_path).await.unwrap(), source_contents);
        assert!(!at.exists());
    }
}
