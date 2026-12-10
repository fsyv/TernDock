use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tempfile::NamedTempFile;
use uuid::Uuid;

const STALE_PART_AGE: Duration = Duration::from_secs(5 * 60);
const ORPHAN_GRACE: Duration = Duration::from_secs(30);
const THUMBNAIL_PREFIX: &str = "netcatty-thumbnail-";
pub(super) const DURATION_PREFIX: &str = "netcatty-duration-";
pub(super) const MAX_THUMBNAIL_BYTES: usize = 256 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FileKind {
    Video,
    VideoPart,
    Thumbnail,
    ThumbnailPart,
    DurationPart,
}

impl FileKind {
    fn suffix(self) -> &'static str {
        match self {
            Self::Video => ".webm",
            Self::VideoPart => ".webm.part",
            Self::Thumbnail => ".jpg",
            Self::ThumbnailPart => ".jpg.part",
            Self::DurationPart => ".webm.part.dur",
        }
    }

    fn parse(name: &str) -> Option<(&str, Self)> {
        [
            Self::Video,
            Self::VideoPart,
            Self::Thumbnail,
            Self::ThumbnailPart,
        ]
        .into_iter()
        .find_map(|kind| {
            let id = name.strip_suffix(kind.suffix())?;
            valid_id(id).then_some((id, kind))
        })
        .or_else(|| {
            if temporary_name(name, DURATION_PREFIX, Self::DurationPart.suffix()) {
                Some(("", Self::DurationPart))
            } else {
                temporary_name(name, THUMBNAIL_PREFIX, Self::ThumbnailPart.suffix())
                    .then_some(("", Self::ThumbnailPart))
            }
        })
    }
}

fn temporary_name(name: &str, prefix: &str, suffix: &str) -> bool {
    name.strip_prefix(prefix)
        .and_then(|name| name.strip_suffix(suffix))
        .is_some_and(|suffix| {
            suffix.len() == 6 && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        })
}

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 36 && Uuid::parse_str(id).is_ok()
}

struct Writer {
    owner: String,
    file: File,
    bytes: u64,
    error: Option<String>,
}

struct Entry {
    id: String,
    kind: FileKind,
    path: PathBuf,
    bytes: u64,
    modified: SystemTime,
}

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Retention {
    pub protected_ids: Vec<String>,
    pub referenced_ids: Option<Vec<String>>,
    pub max_bytes: Option<u64>,
    pub retention_days: Option<f64>,
}

pub(super) struct Store {
    pub path: PathBuf,
    writers: HashMap<String, Writer>,
    finalizing: HashSet<String>,
}

pub(super) struct Finalization {
    writer: Writer,
    source: PathBuf,
    destination: PathBuf,
    directory: PathBuf,
}

impl Finalization {
    pub(super) fn publish(self, duration: f64) -> io::Result<(u64, bool)> {
        let Self {
            mut writer,
            source,
            destination,
            directory,
        } = self;
        if let Some(error) = writer.error.take() {
            return Err(io::Error::other(error));
        }
        let converted = super::webm::normalize_mp4(&mut writer.file, &source, &directory)?;
        let transcoded = converted.is_some();
        let replacement = if converted.is_some() {
            converted
        } else {
            super::webm::patch_duration(&mut writer.file, &directory, duration)?
        };
        if let Some(replacement) = replacement {
            let bytes = replacement.as_file().metadata()?.len();
            replacement.as_file().sync_data()?;
            replacement.persist_noclobber(&destination)?;
            drop(writer.file);
            let _ = unlink(&source);
            Ok((bytes, transcoded))
        } else {
            let bytes = writer.file.metadata()?.len();
            writer.file.sync_data()?;
            drop(writer.file);
            fs::rename(&source, &destination)?;
            Ok((bytes, false))
        }
    }
}

fn open_part(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options.open(path)
}

fn unlink(path: &Path) -> io::Result<bool> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

impl Store {
    pub(super) fn new(path: PathBuf) -> Self {
        Self {
            path,
            writers: HashMap::new(),
            finalizing: HashSet::new(),
        }
    }

    pub(super) fn ensure_directory(&self) -> io::Result<()> {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&self.path)
    }

    fn file(&self, id: &str, kind: FileKind) -> PathBuf {
        self.path.join(format!("{id}{}", kind.suffix()))
    }

    pub(super) fn begin(&mut self, owner: String) -> io::Result<String> {
        self.ensure_directory()?;
        let id = Uuid::new_v4().to_string();
        let file = open_part(&self.file(&id, FileKind::VideoPart))?;
        self.writers.insert(
            id.clone(),
            Writer {
                owner,
                file,
                bytes: 0,
                error: None,
            },
        );
        Ok(id)
    }

    pub(super) fn append(&mut self, owner: &str, id: &str, bytes: &[u8]) -> Result<u64, String> {
        let writer = self
            .writers
            .get_mut(id)
            .filter(|writer| writer.owner == owner)
            .ok_or("Recording session is not active")?;
        if let Some(error) = &writer.error {
            return Err(error.clone());
        }
        if let Err(error) = writer.file.write_all(bytes) {
            writer.error = Some(error.to_string());
            return Err(error.to_string());
        }
        writer.bytes += bytes.len() as u64;
        Ok(writer.bytes)
    }

    fn owns(&self, owner: &str, id: &str) -> bool {
        self.writers
            .get(id)
            .is_some_and(|writer| writer.owner == owner)
    }

    pub(super) fn start_finish(&mut self, owner: &str, id: &str) -> Result<Finalization, String> {
        if !self.owns(owner, id) {
            return Err("Recording session not found".into());
        }
        let writer = self.writers.remove(id).unwrap();
        self.finalizing.insert(id.to_owned());
        Ok(Finalization {
            writer,
            source: self.file(id, FileKind::VideoPart),
            destination: self.file(id, FileKind::Video),
            directory: self.path.clone(),
        })
    }

    pub(super) fn end_finish(&mut self, id: &str, published: bool) {
        self.finalizing.remove(id);
        if !published {
            let _ = self.remove_files(
                id,
                [
                    FileKind::VideoPart,
                    FileKind::Thumbnail,
                    FileKind::ThumbnailPart,
                ],
            );
        }
    }

    fn busy(&self, id: &str) -> bool {
        self.writers.contains_key(id) || self.finalizing.contains(id)
    }

    fn remove_files(
        &self,
        id: &str,
        kinds: impl IntoIterator<Item = FileKind>,
    ) -> io::Result<bool> {
        let mut removed = false;
        for kind in kinds {
            removed |= unlink(&self.file(id, kind))?;
        }
        Ok(removed)
    }

    pub(super) fn abort(&mut self, owner: &str, id: &str) -> io::Result<bool> {
        if !valid_id(id)
            || self.finalizing.contains(id)
            || self
                .writers
                .get(id)
                .is_some_and(|writer| writer.owner != owner)
        {
            return Ok(false);
        }
        drop(self.writers.remove(id));
        // Aborting a stale or already completed handle must preserve the completed recording.
        if !self.file(id, FileKind::Video).is_file() {
            self.remove_files(
                id,
                [
                    FileKind::VideoPart,
                    FileKind::Thumbnail,
                    FileKind::ThumbnailPart,
                ],
            )?;
        }
        Ok(true)
    }

    pub(super) fn close_window(&mut self, owner: &str) {
        let active: Vec<_> = self
            .writers
            .iter()
            .filter(|(_, writer)| writer.owner == owner)
            .map(|(id, _)| id.clone())
            .collect();
        for id in active {
            let _ = self.abort(owner, &id);
        }
    }

    pub(super) fn thumbnail(&self, id: &str, bytes: &[u8]) -> io::Result<()> {
        if !valid_id(id) || bytes.is_empty() || bytes.len() > MAX_THUMBNAIL_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid thumbnail id or data",
            ));
        }
        self.ensure_directory()?;
        let mut output = tempfile::Builder::new()
            .prefix(THUMBNAIL_PREFIX)
            .suffix(".jpg.part")
            .tempfile_in(&self.path)?;
        output.write_all(bytes)?;
        output.persist(self.file(id, FileKind::Thumbnail))?;
        Ok(())
    }

    pub(super) fn open(&self, id: &str, kind: FileKind) -> io::Result<File> {
        if !valid_id(id) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid recording id",
            ));
        }
        let path = self.file(id, kind);
        if !fs::symlink_metadata(&path)?.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "Recording file not found",
            ));
        }
        File::open(path)
    }

    pub(super) fn delete(&mut self, id: &str) -> io::Result<bool> {
        if !valid_id(id) || self.finalizing.contains(id) {
            return Ok(false);
        }
        drop(self.writers.remove(id));
        self.remove_files(
            id,
            [
                FileKind::Video,
                FileKind::VideoPart,
                FileKind::Thumbnail,
                FileKind::ThumbnailPart,
            ],
        )
    }

    fn entries(&self) -> io::Result<Vec<Entry>> {
        let files = match fs::read_dir(&self.path) {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error),
        };
        Ok(files
            .filter_map(|entry| {
                let entry = entry.ok()?;
                let name = entry.file_name();
                let (id, kind) = FileKind::parse(name.to_str()?)?;
                let metadata = entry.metadata().ok()?;
                if !metadata.is_file() {
                    return None;
                }
                Some(Entry {
                    id: id.to_owned(),
                    kind,
                    path: entry.path(),
                    bytes: metadata.len(),
                    modified: metadata.modified().unwrap_or(UNIX_EPOCH),
                })
            })
            .collect())
    }

    pub(super) fn stats(&self) -> io::Result<Value> {
        let mut count = 0;
        let mut bytes = 0u64;
        for entry in self.entries()? {
            if matches!(entry.kind, FileKind::Video | FileKind::Thumbnail) {
                count += usize::from(entry.kind == FileKind::Video);
                bytes = bytes.saturating_add(entry.bytes);
            }
        }
        Ok(json!({ "count": count, "totalBytes": bytes, "dirPath": self.path }))
    }

    pub(super) fn clear(&self, protected: &[String]) -> io::Result<usize> {
        let protected: HashSet<_> = protected.iter().map(String::as_str).collect();
        let mut deleted = 0;
        for entry in self.entries()? {
            if self.busy(&entry.id) || protected.contains(entry.id.as_str()) {
                continue;
            }
            if unlink(&entry.path).unwrap_or(false)
                && matches!(entry.kind, FileKind::Video | FileKind::VideoPart)
            {
                deleted += 1;
            }
        }
        Ok(deleted)
    }

    pub(super) fn cleanup(&self, policy: &Retention) -> io::Result<usize> {
        let protected: HashSet<_> = policy.protected_ids.iter().map(String::as_str).collect();
        let referenced = policy
            .referenced_ids
            .as_ref()
            .map(|list| list.iter().map(String::as_str).collect::<HashSet<_>>());
        let now = SystemTime::now();
        let stale = |entry: &Entry| {
            now.duration_since(entry.modified).unwrap_or_default() >= STALE_PART_AGE
        };
        let expiration = policy
            .retention_days
            .and_then(|days| Duration::try_from_secs_f64(days * 86400.0).ok())
            .filter(|age| !age.is_zero());
        let discard = |entry: &Entry| {
            let age = now.duration_since(entry.modified).unwrap_or_default();
            !self.busy(&entry.id)
                && !protected.contains(entry.id.as_str())
                && (age >= ORPHAN_GRACE
                    && referenced
                        .as_ref()
                        .is_some_and(|ids| !ids.contains(entry.id.as_str()))
                    || expiration.is_some_and(|limit| age > limit))
        };

        let mut deleted = 0;
        let mut videos = Vec::new();
        let mut thumbnails = Vec::new();
        for entry in self.entries()? {
            let busy = self.busy(&entry.id);
            match entry.kind {
                FileKind::Video => {
                    if discard(&entry) && unlink(&entry.path).unwrap_or(false) {
                        let _ = unlink(&self.file(&entry.id, FileKind::Thumbnail));
                        deleted += 1;
                    } else {
                        videos.push(entry);
                    }
                }
                FileKind::Thumbnail => thumbnails.push(entry),
                _ if !busy && stale(&entry) => {
                    let removed = unlink(&entry.path).unwrap_or(false);
                    deleted += usize::from(removed && entry.kind == FileKind::VideoPart);
                }
                _ => {}
            }
        }

        let mut surviving: HashSet<_> = videos.iter().map(|entry| entry.id.as_str()).collect();
        if let Some(quota) = policy.max_bytes.filter(|quota| *quota > 0) {
            let mut total = videos
                .iter()
                .fold(0u64, |sum, entry| sum.saturating_add(entry.bytes));
            let mut by_age: Vec<_> = videos.iter().collect();
            by_age.sort_by_key(|entry| entry.modified);
            for entry in by_age {
                if total <= quota {
                    break;
                }
                if !protected.contains(entry.id.as_str())
                    && !self.busy(&entry.id)
                    && unlink(&entry.path).unwrap_or(false)
                {
                    total -= entry.bytes;
                    surviving.remove(entry.id.as_str());
                    let _ = unlink(&self.file(&entry.id, FileKind::Thumbnail));
                    deleted += 1;
                }
            }
        }
        for thumbnail in thumbnails {
            if !surviving.contains(thumbnail.id.as_str()) && discard(&thumbnail) {
                let _ = unlink(&thumbnail.path);
            }
        }
        Ok(deleted)
    }
}

pub(super) fn export(mut source: File, target: &Path) -> io::Result<()> {
    let directory = target
        .parent()
        .ok_or_else(|| io::Error::other("Invalid export path"))?;
    let mut output = NamedTempFile::new_in(directory)?;
    io::copy(&mut source, &mut output)?;
    output.persist(target)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recordings_keep_protected_clips_and_remove_only_owned_unfinished_files() {
        let directory = tempfile::tempdir().unwrap();
        let mut store = Store::new(directory.path().to_owned());
        let saved = store.begin("main".into()).unwrap();
        assert_eq!(store.append("main", &saved, &[42; 20]).unwrap(), 20);
        assert!(store.append("settings", &saved, &[11]).is_err());
        assert!(!store.abort("settings", &saved).unwrap());
        let saved_job = store.start_finish("main", &saved).unwrap();
        assert!(!store.delete(&saved).unwrap());
        assert_eq!(saved_job.publish(1000.0).unwrap(), (20, false));
        store.end_finish(&saved, true);
        store.thumbnail(&saved, &[0xff, 0xd8, 0xff, 0xd9]).unwrap();
        let evict = store.begin("main".into()).unwrap();
        store.append("main", &evict, &[11; 32]).unwrap();
        store
            .start_finish("main", &evict)
            .unwrap()
            .publish(0.0)
            .unwrap();
        store.end_finish(&evict, true);
        let active = store.begin("main".into()).unwrap();
        let other = store.begin("settings".into()).unwrap();
        let unrelated = directory.path().join("unmanaged.webm.part.dur");
        fs::write(&unrelated, "existing").unwrap();
        let policy = Retention {
            protected_ids: vec![saved.clone()],
            max_bytes: Some(1),
            ..Default::default()
        };
        assert_eq!(store.cleanup(&policy).unwrap(), 1);
        assert!(store.open(&evict, FileKind::Video).is_err());
        assert_eq!(store.stats().unwrap()["totalBytes"], 24);
        assert_eq!(store.clear(&policy.protected_ids).unwrap(), 0);
        store.close_window("main");
        assert!(!store.file(&active, FileKind::VideoPart).exists());
        assert!(store.file(&other, FileKind::VideoPart).is_file());
        assert!(store.open(&saved, FileKind::Thumbnail).is_ok());
        assert!(unrelated.is_file());
    }
}
