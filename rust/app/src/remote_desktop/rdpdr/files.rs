use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use cap_fs_ext::MetadataExt;
use cap_std::{
    ambient_authority,
    fs::{Dir, File, Metadata},
};
use serde::Serialize;
use serde_json::{Value, json};

pub(super) type Status = u32;
pub(super) const NO_MORE_FILES: Status = 0x80000006;
pub(super) const UNSUCCESSFUL: Status = 0xc0000001;
pub(super) const INVALID_PARAMETER: Status = 0xc000000d;
pub(super) const NO_SUCH_FILE: Status = 0xc000000f;
pub(super) const ACCESS_DENIED: Status = 0xc0000022;
pub(super) const NAME_INVALID: Status = 0xc0000033;
pub(super) const NAME_NOT_FOUND: Status = 0xc0000034;
pub(super) const COLLISION: Status = 0xc0000035;
pub(super) const PATH_NOT_FOUND: Status = 0xc000003a;
pub(super) const DISK_FULL: Status = 0xc000007f;
pub(super) const INSUFFICIENT_RESOURCES: Status = 0xc000009a;
pub(super) const MEDIA_WRITE_PROTECTED: Status = 0xc00000a2;
pub(super) const IS_DIRECTORY: Status = 0xc00000ba;
pub(super) const NOT_SUPPORTED: Status = 0xc00000bb;
pub(super) const DIRECTORY_NOT_EMPTY: Status = 0xc0000101;
pub(super) const NOT_A_DIRECTORY: Status = 0xc0000103;

pub(super) fn map_error(error: io::Error) -> Status {
    error_status(&error)
}

pub(super) fn error_status(error: &io::Error) -> Status {
    match error.kind() {
        ErrorKind::NotFound => NAME_NOT_FOUND,
        ErrorKind::PermissionDenied | ErrorKind::CrossesDevices => ACCESS_DENIED,
        ErrorKind::AlreadyExists => COLLISION,
        ErrorKind::NotADirectory => NOT_A_DIRECTORY,
        ErrorKind::IsADirectory => IS_DIRECTORY,
        ErrorKind::DirectoryNotEmpty => DIRECTORY_NOT_EMPTY,
        ErrorKind::ReadOnlyFilesystem => MEDIA_WRITE_PROTECTED,
        ErrorKind::StorageFull | ErrorKind::QuotaExceeded => DISK_FULL,
        ErrorKind::OutOfMemory => INSUFFICIENT_RESOURCES,
        ErrorKind::InvalidInput => NAME_INVALID,
        _ => UNSUCCESSFUL,
    }
}

pub(super) struct Drive {
    pub root: Dir,
    pub path: PathBuf,
    pub name: String,
    pub read_only: bool,
}

pub(super) struct Target {
    pub entry: PathBuf,
    pub contents: PathBuf,
    pub metadata: Option<Metadata>,
    pub symlink: bool,
}

fn capability_path(path: &Path) -> &Path {
    if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    }
}

impl Drive {
    pub(super) fn open(path: &Path, name: Option<&str>, read_only: bool) -> io::Result<Self> {
        let path = fs::canonicalize(path)?;
        let root = Dir::open_ambient_dir(&path, ambient_authority())?;
        let name = sanitize_name(name, &path);
        Ok(Self {
            root,
            path,
            name,
            read_only,
        })
    }

    pub(super) fn same_root(&self, other: &Self) -> bool {
        if self.path != other.path {
            return false;
        }
        match (self.root.dir_metadata(), other.root.dir_metadata()) {
            (Ok(first), Ok(second)) => first.dev() == second.dev() && first.ino() == second.ino(),
            _ => false,
        }
    }

    fn existing(&self, path: &Path) -> Result<(PathBuf, Metadata), Status> {
        let path = capability_path(path);
        match self.root.metadata(path) {
            Ok(metadata) => Ok((path.to_owned(), metadata)),
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                // The capability API rejects absolute link targets. Resolve in-root links
                // for compatibility, then open the relative result through the same capability.
                let real = fs::canonicalize(self.path.join(path)).map_err(|_| ACCESS_DENIED)?;
                let relative = real.strip_prefix(&self.path).map_err(|_| ACCESS_DENIED)?;
                let relative = capability_path(relative).to_owned();
                let metadata = self.root.metadata(&relative).map_err(map_error)?;
                Ok((relative, metadata))
            }
            Err(error) => Err(map_error(error)),
        }
    }

    pub(super) fn target(&self, relative: &Path) -> Result<Target, Status> {
        let Some(name) = relative.file_name() else {
            return Ok(Target {
                entry: PathBuf::from("."),
                contents: PathBuf::from("."),
                metadata: Some(self.root.dir_metadata().map_err(map_error)?),
                symlink: false,
            });
        };
        let (parent, metadata) = self
            .existing(relative.parent().unwrap_or(Path::new("")))
            .map_err(|status| {
                if matches!(status, NAME_NOT_FOUND | NOT_A_DIRECTORY) {
                    PATH_NOT_FOUND
                } else {
                    status
                }
            })?;
        if !metadata.is_dir() {
            return Err(PATH_NOT_FOUND);
        }
        let entry = parent.join(name);
        match self.root.symlink_metadata(&entry) {
            Ok(metadata) if metadata.is_symlink() => {
                let (contents, metadata) = self.existing(&entry).map_err(|_| ACCESS_DENIED)?;
                Ok(Target {
                    entry,
                    contents,
                    metadata: Some(metadata),
                    symlink: true,
                })
            }
            Ok(metadata) => Ok(Target {
                contents: entry.clone(),
                entry,
                metadata: Some(metadata),
                symlink: false,
            }),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Target {
                contents: entry.clone(),
                entry,
                metadata: None,
                symlink: false,
            }),
            Err(error) => Err(map_error(error)),
        }
    }
}

pub(super) fn relative_path(raw: &str) -> Result<PathBuf, Status> {
    if raw.contains([':', '\0']) {
        return Err(ACCESS_DENIED);
    }
    let mut relative = PathBuf::new();
    for name in raw
        .split(['/', '\\'])
        .filter(|name| !matches!(*name, "" | "."))
    {
        if name == ".." || cfg!(windows) && windows_reserved(name) {
            return Err(ACCESS_DENIED);
        }
        relative.push(name);
    }
    Ok(relative)
}

fn windows_reserved(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    name.ends_with(['.', ' '])
        || matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        })
}

pub(super) fn sanitize_name(name: Option<&str>, fallback: &Path) -> String {
    let name = name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            fallback
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Shared")
        });
    let cleaned = name.replace(['\0', '\\', '/', ':', '*', '?', '"', '<', '>', '|'], "_");
    let cleaned = cleaned.split_whitespace().collect::<Vec<_>>().join(" ");
    let result: String = cleaned.chars().take(64).collect();
    if result.is_empty() {
        "Shared".into()
    } else {
        result
    }
}

pub(super) fn wildcard(name: &str, pattern: &str) -> bool {
    fn matches(name: &[u16], pattern: &[u16]) -> bool {
        let (mut y, mut x) = (0, 0);
        let mut star = None;
        while y < name.len() {
            match pattern.get(x) {
                Some(&unit) if unit == u16::from(b'*') => {
                    x += 1;
                    star = Some((x, y));
                }
                Some(&unit) if unit == u16::from(b'?') || unit == name[y] => {
                    x += 1;
                    y += 1;
                }
                _ => {
                    let Some((retry, served)) = star else {
                        return false;
                    };
                    x = retry;
                    y = served + 1;
                    star = Some((retry, y));
                }
            }
        }
        pattern[x..].iter().all(|&unit| unit == u16::from(b'*'))
    }

    if matches!(pattern, "" | "*" | "*.*") {
        return true;
    }
    let name: Vec<u16> = name.to_lowercase().encode_utf16().collect();
    let pattern = pattern.to_lowercase();
    if let Some(prefix) = pattern.strip_suffix(".*") {
        let prefix: Vec<u16> = prefix.encode_utf16().collect();
        return matches(&name, &prefix)
            || name.iter().enumerate().any(|(position, &unit)| {
                unit == u16::from(b'.') && matches(&name[..position], &prefix)
            });
    }
    matches(&name, &pattern.encode_utf16().collect::<Vec<_>>())
}

const WINDOWS_EPOCH: i128 = 116_444_736_000_000_000;

fn to_file_time(time: SystemTime) -> String {
    let elapsed = match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_millis() as i128,
        Err(error) => -(error.duration().as_millis() as i128),
    };
    (WINDOWS_EPOCH + elapsed * 10_000).max(0).to_string()
}

pub(super) fn file_time(value: io::Result<cap_std::time::SystemTime>) -> String {
    value.map_or_else(|_| "0".into(), |value| to_file_time(value.into_std()))
}

pub(super) fn parse_time(value: Option<&Value>) -> Option<SystemTime> {
    let value = value?;
    let ticks = value.as_str().map_or_else(
        || value.as_u64().map(i128::from),
        |value| value.trim().parse::<i128>().ok(),
    )?;
    let ticks = ticks.checked_sub(WINDOWS_EPOCH)?;
    if ticks < 0 {
        return None;
    }
    let seconds = u64::try_from(ticks / 10_000_000).ok()?;
    UNIX_EPOCH.checked_add(Duration::new(seconds, (ticks % 10_000_000) as u32 * 100))
}

pub(super) fn set_file_times(
    file: &File,
    atime: Option<SystemTime>,
    mtime: Option<SystemTime>,
) -> Result<(), Status> {
    let file = file.try_clone().map_err(map_error)?.into_std();
    let mut times = fs::FileTimes::new();
    if let Some(atime) = atime {
        times = times.set_accessed(atime);
    }
    if let Some(mtime) = mtime {
        times = times.set_modified(mtime);
    }
    file.set_times(times).map_err(map_error)
}

pub(super) fn change_time(metadata: &Metadata) -> String {
    #[cfg(unix)]
    {
        use cap_std::fs::MetadataExt;
        let nanos =
            i128::from(metadata.ctime()) * 1_000_000_000 + i128::from(metadata.ctime_nsec());
        (WINDOWS_EPOCH + nanos / 1_000_000 * 10_000)
            .max(0)
            .to_string()
    }
    #[cfg(not(unix))]
    file_time(metadata.modified())
}

pub(super) fn links(metadata: &Metadata) -> u64 {
    if metadata.is_dir() {
        1
    } else {
        metadata.nlink().max(1)
    }
}

pub(super) fn allocation(metadata: &Metadata) -> u64 {
    if metadata.is_dir() {
        0
    } else {
        metadata.len().saturating_add(4095) & !4095
    }
}

pub(super) fn attributes(metadata: &Metadata, name: &str, read_only: bool) -> u32 {
    let attributes = if metadata.is_dir() { 0x10 } else { 0x20 };
    attributes
        | if name.starts_with('.') && name.len() > 1 && name != ".." {
            0x2
        } else {
            0
        }
        | u32::from(read_only || metadata.permissions().readonly())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Entry {
    file_name: String,
    creation_time: String,
    last_access_time: String,
    last_write_time: String,
    change_time: String,
    end_of_file: u64,
    allocation_size: u64,
    file_attributes: u32,
}

impl Entry {
    pub(super) fn new(file_name: String, metadata: &Metadata, read_only: bool) -> Self {
        let file_attributes = attributes(metadata, &file_name, read_only);
        Self {
            file_name,
            creation_time: file_time(metadata.created().or_else(|_| metadata.modified())),
            last_access_time: file_time(metadata.accessed()),
            last_write_time: file_time(metadata.modified()),
            change_time: change_time(metadata),
            end_of_file: if metadata.is_dir() { 0 } else { metadata.len() },
            allocation_size: allocation(metadata),
            file_attributes,
        }
    }
}

pub(super) fn volume_information(drive: &Drive, device: u32, class: u32) -> Result<Value, Status> {
    let result = match class {
        1 => {
            let metadata = drive.root.dir_metadata().map_err(map_error)?;
            json!({ "volume": {
                "creationTime": file_time(metadata.created().or_else(|_| metadata.modified())),
                "serialNumber": device.wrapping_mul(2654435761).max(1),
                "supportsObjects": false,
                "label": drive.name,
            } })
        }
        3 | 7 => {
            let (block, total, available, free) = fs2::statvfs(&drive.path)
                .ok()
                .filter(|stats| stats.allocation_granularity() > 0)
                .map_or((4096, 1024 * 1024, 512 * 1024, 512 * 1024), |stats| {
                    let block = stats.allocation_granularity();
                    (
                        block,
                        stats.total_space() / block,
                        stats.available_space() / block,
                        stats.free_space() / block,
                    )
                });
            if class == 3 {
                json!({ "size": {
                    "totalAllocationUnits": total, "availableAllocationUnits": available,
                    "sectorsPerAllocationUnit": 1, "bytesPerSector": block,
                } })
            } else {
                json!({ "fullSize": {
                    "totalAllocationUnits": total, "callerAvailableAllocationUnits": available,
                    "actualAvailableAllocationUnits": free, "sectorsPerAllocationUnit": 1, "bytesPerSector": block,
                } })
            }
        }
        4 => json!({ "device": {
            "deviceType": 7,
            "characteristics": 0x10 | if drive.read_only { 0x2 } else { 0 },
        } }),
        5 => json!({ "attribute": {
            "attributes": 0x7 | if drive.read_only { 0x0008_0000 } else { 0 },
            "maxComponentNameLen": 255,
            "fileSystemName": "NTFS",
        } }),
        _ => return Err(NOT_SUPPORTED),
    };
    Ok(result)
}
