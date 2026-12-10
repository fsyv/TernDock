use std::io;
use std::path::{Path, PathBuf};

use tempfile::NamedTempFile;
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use zmodem2::{FileInfo, Position};

pub(super) enum Source {
    Path(PathBuf),
    Bytes(Vec<u8>),
}

pub(super) struct Offer {
    pub(super) name: String,
    pub(super) source: Source,
    pub(super) replacement: Option<crate::ssh::zmodem::Conflict>,
}

pub(super) struct Upload {
    pub(super) name: String,
    pub(super) size: u32,
    pub(super) bytes: Option<Vec<u8>>,
    file: Option<File>,
    modified: Option<u32>,
    mode: u32,
    pub(super) transferred: u32,
    pub(super) sent_eof: bool,
    pub(super) replacement: Option<crate::ssh::zmodem::Replacement>,
}

impl Upload {
    pub(super) async fn open(offer: Offer) -> io::Result<Self> {
        let (file, bytes, size, modified, mode) = match offer.source {
            Source::Path(path) => {
                if !tokio::fs::metadata(&path).await?.is_file() {
                    return Err(io::Error::other("ZMODEM requires a regular file"));
                }
                let file = File::open(path).await?;
                let metadata = file.metadata().await?;
                if !metadata.is_file() {
                    return Err(io::Error::other("ZMODEM requires a regular file"));
                }
                let modified = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .and_then(|duration| u32::try_from(duration.as_secs()).ok());
                #[cfg(unix)]
                let mode = {
                    use std::os::unix::fs::MetadataExt;
                    0o100000 | (metadata.mode() & 0o777)
                };
                #[cfg(windows)]
                let mode = if metadata.permissions().readonly() {
                    0o100444
                } else {
                    0o100666
                };
                (Some(file), None, metadata.len(), modified, mode)
            }
            Source::Bytes(bytes) => {
                let size = bytes.len() as u64;
                (None, Some(bytes), size, None, 0o100644)
            }
        };
        let size = u32::try_from(size)
            .map_err(|_| io::Error::other("The file exceeds the ZMODEM size limit"))?;
        Ok(Self {
            name: offer.name,
            size,
            bytes,
            file,
            modified,
            mode,
            transferred: 0,
            sent_eof: false,
            replacement: offer.replacement.map(|conflict| conflict.replacement()),
        })
    }

    pub(super) fn info(&self) -> FileInfo<'_> {
        let name = self
            .replacement
            .as_ref()
            .and_then(|file| file.name())
            .unwrap_or(&self.name);
        let mut info =
            FileInfo::new(name.as_bytes(), Some(Position::new(self.size))).with_mode(self.mode);
        info.modified = self.modified;
        info
    }

    pub(super) async fn read(
        &mut self,
        offset: u32,
        length: usize,
        buffer: &mut Vec<u8>,
    ) -> io::Result<()> {
        let start = offset as usize;
        let end = (self.size as usize).min(start.saturating_add(length));
        if start >= end {
            return Err(io::Error::other("ZMODEM requested an invalid file offset"));
        }
        if let Some(bytes) = &self.bytes {
            buffer.clear();
            buffer.extend_from_slice(&bytes[start..end]);
        } else if let Some(file) = &mut self.file {
            file.seek(io::SeekFrom::Start(u64::from(offset))).await?;
            buffer.resize(end - start, 0);
            file.read_exact(buffer).await?;
        }
        self.transferred = self.transferred.max(end as u32);
        Ok(())
    }
}

pub(super) struct Download {
    pub(super) name: String,
    pub(super) size: u32,
    pub(super) transferred: u32,
    destination: PathBuf,
    file: File,
    pending: NamedTempFile,
}

impl Download {
    pub(super) fn new(directory: &Path, name: String, size: u32) -> io::Result<Self> {
        let pending = tempfile::Builder::new()
            .prefix(".netcatty-zmodem-")
            .tempfile_in(directory)?;
        let file = File::from_std(pending.reopen()?);
        Ok(Self {
            name,
            size,
            transferred: 0,
            pending,
            file,
            destination: directory.into(),
        })
    }

    pub(super) async fn write(&mut self, bytes: &[u8]) -> io::Result<()> {
        let total = self
            .transferred
            .checked_add(bytes.len() as u32)
            .ok_or_else(|| io::Error::other("The download exceeds the ZMODEM size limit"))?;
        if self.size != 0 && total > self.size {
            return Err(io::Error::other(
                "Received more bytes than the sender announced",
            ));
        }
        self.file.write_all(bytes).await?;
        self.transferred = total;
        Ok(())
    }

    pub(super) async fn commit(mut self) -> io::Result<()> {
        if self.size != 0 && self.transferred != self.size {
            return Err(io::Error::other(
                "Received fewer bytes than the sender announced",
            ));
        }
        self.file.flush().await?;
        self.file.sync_all().await?;
        drop(self.file.into_std().await);
        let mut pending = self.pending;
        for index in 0..10000 {
            let name = duplicate_name(&self.name, index);
            match pending.persist_noclobber(self.destination.join(name)) {
                Ok(_) => return Ok(()),
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    pending = error.file
                }
                Err(error) => return Err(error.error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "No available ZMODEM download filename",
        ))
    }
}

pub(super) fn file_name(raw: &str) -> io::Result<String> {
    let name = raw.rsplit(['/', '\\']).next().unwrap_or_default();
    if name.is_empty()
        || matches!(name, "." | "..")
        || name.chars().any(char::is_control)
        || (cfg!(windows)
            && (name.contains([':', '<', '>', '"', '|', '?', '*']) || name.ends_with(['.', ' '])))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid ZMODEM filename",
        ));
    }
    Ok(name.into())
}

fn duplicate_name(name: &str, index: usize) -> String {
    if index == 0 {
        return name.into();
    }
    name.rsplit_once('.')
        .filter(|(stem, _)| !stem.is_empty())
        .map_or_else(
            || format!("{name} ({index})"),
            |(stem, extension)| format!("{stem} ({index}).{extension}"),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_interrupted_download_removes_its_partial_file_and_keeps_the_existing_file() {
        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("test.bin");
        std::fs::write(&existing, b"original").unwrap();
        let mut download = Download::new(directory.path(), "test.bin".into(), 1000).unwrap();
        download.write(b"partial data").await.unwrap();
        drop(download);
        assert_eq!(std::fs::read(&existing).unwrap(), b"original");
        assert_eq!(directory.path().read_dir().unwrap().count(), 1);
    }
}
