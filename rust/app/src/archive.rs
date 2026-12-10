use std::ffi::OsStr;
use std::fs::{self, File, FileTimes, Metadata};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bzip2::read::MultiBzDecoder;
use chrono::{Local, NaiveDateTime, TimeZone};
use encoding_rs::{BIG5, EUC_KR, Encoding, GB18030, SHIFT_JIS};
use flate2::read::MultiGzDecoder;
use lzma_rust2::XzReader;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

pub(crate) mod compress;
pub(crate) mod packed;
mod publish;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Tar,
    TarGzip,
    TarBzip2,
    TarXz,
    TarZstd,
    Zip,
    Gzip,
    Bzip2,
    Xz,
}

const SUFFIXES: &[(&str, Kind)] = &[
    (".tar.gz", Kind::TarGzip),
    (".tgz", Kind::TarGzip),
    (".tar.bz2", Kind::TarBzip2),
    (".tbz2", Kind::TarBzip2),
    (".tar.bzip2", Kind::TarBzip2),
    (".tar.xz", Kind::TarXz),
    (".txz", Kind::TarXz),
    (".tar.zst", Kind::TarZstd),
    (".tzst", Kind::TarZstd),
    (".tar", Kind::Tar),
    (".zip", Kind::Zip),
    (".gz", Kind::Gzip),
    (".bz2", Kind::Bzip2),
    (".xz", Kind::Xz),
];

pub(crate) fn detect(name: &str) -> Option<(Kind, &str)> {
    let lower = name.to_ascii_lowercase();
    SUFFIXES.iter().find_map(|(suffix, kind)| {
        if name.len() > suffix.len() && lower.ends_with(suffix) {
            Some((*kind, &name[..name.len() - suffix.len()]))
        } else {
            None
        }
    })
}

pub(crate) fn deadline(size: u64) -> Duration {
    if size == 0 {
        return Duration::from_secs(600);
    }
    let additional = size.div_ceil(10 * 1024 * 1024).saturating_mul(30);
    Duration::from_secs(60_u64.saturating_add(additional).min(600))
}

pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

pub(super) fn link_or_reparse(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    metadata.is_symlink()
}

fn validate_name(name: &OsStr) -> io::Result<()> {
    let text = name.to_string_lossy();
    if text.contains('\0') {
        return Err(invalid("Invalid name in the archive"));
    }
    #[cfg(windows)]
    {
        let stem = text
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_uppercase();
        let device = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|number| {
                matches!(
                    number,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
        if text.ends_with(['.', ' '])
            || device
            || text
                .chars()
                .any(|c| c.is_control() || "<>:\"/\\|?*".contains(c))
        {
            return Err(invalid("The archive contains a name reserved by Windows"));
        }
    }
    Ok(())
}

fn relative_member(path: &Path) -> io::Result<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                validate_name(name)?;
                relative.push(name);
            }
            _ => {
                return Err(invalid(
                    "An archive entry goes outside the extraction directory",
                ));
            }
        }
    }
    Ok(relative)
}

fn relative_link(member: &Path, link: &Path) -> io::Result<PathBuf> {
    let mut resolved = member.parent().unwrap_or(Path::new("")).to_owned();
    let mut entered_component = false;
    for component in link.components() {
        match component {
            Component::CurDir => {}
            Component::Normal(name) => {
                validate_name(name)?;
                resolved.push(name);
                entered_component = true;
            }
            Component::ParentDir if !entered_component && resolved.pop() => {}
            _ => {
                return Err(invalid(
                    "An archive link goes outside the extraction directory",
                ));
            }
        }
    }
    if link.as_os_str().is_empty() {
        return Err(invalid("The archive contains an empty link target"));
    }
    Ok(resolved)
}

struct Deadline<R> {
    reader: R,
    expires: Instant,
}

impl<R> Deadline<R> {
    fn check(&self) -> io::Result<()> {
        if Instant::now() >= self.expires {
            Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Archive extraction timed out",
            ))
        } else {
            Ok(())
        }
    }
}

impl<R: Read> Read for Deadline<R> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.reader.read(buffer)
    }
}

impl<R: Seek> Seek for Deadline<R> {
    fn seek(&mut self, offset: SeekFrom) -> io::Result<u64> {
        self.check()?;
        self.reader.seek(offset)
    }
}

struct Link {
    member: PathBuf,
    target: PathBuf,
    symbolic: bool,
}

fn decoder(reader: impl Read + 'static, kind: Kind) -> io::Result<Box<dyn Read>> {
    Ok(match kind {
        Kind::Tar => Box::new(reader),
        Kind::Gzip | Kind::TarGzip => Box::new(MultiGzDecoder::new(reader)),
        Kind::Bzip2 | Kind::TarBzip2 => Box::new(MultiBzDecoder::new(reader)),
        Kind::Xz | Kind::TarXz => Box::new(XzReader::new(reader, true)),
        Kind::TarZstd => Box::new(zstd::stream::read::Decoder::new(reader)?),
        Kind::Zip => return Err(invalid("ZIP requires a seekable archive")),
    })
}

fn output_file(
    content: &mut impl Read,
    output: &Path,
    modified: Option<SystemTime>,
    permissions: Option<u32>,
) -> io::Result<()> {
    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create_new(output)?;
    io::copy(content, &mut file)?;
    if let Some(time) = modified {
        file.set_times(FileTimes::new().set_modified(time))?;
    }
    #[cfg(unix)]
    if let Some(mode) = permissions {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(mode & 0o777))?;
    }
    #[cfg(not(unix))]
    let _ = permissions;
    file.sync_all()
}

#[cfg(unix)]
fn symlink(target: &Path, at: &Path, _resolved: &Path) -> io::Result<()> {
    std::os::unix::fs::symlink(target, at)
}

#[cfg(windows)]
fn symlink(target: &Path, at: &Path, resolved: &Path) -> io::Result<()> {
    if resolved.is_dir() {
        std::os::windows::fs::symlink_dir(target, at)
    } else {
        std::os::windows::fs::symlink_file(target, at)
    }
}

fn add_links(root: &Path, links: Vec<Link>) -> io::Result<()> {
    // All regular entries are fully staged before creating links.
    for link in links.iter().filter(|link| !link.symbolic) {
        let target = root.join(relative_member(&link.target)?);
        let info = fs::symlink_metadata(&target)?;
        if !info.is_file() || link_or_reparse(&info) {
            return Err(invalid("An archive hard link must refer to a regular file"));
        }
        if let Some(parent) = link.member.parent() {
            fs::create_dir_all(root.join(parent))?;
        }
        fs::hard_link(target, root.join(&link.member))?;
    }
    // Stage all link parents before the first symbolic link exists.
    for link in links.iter().filter(|link| link.symbolic) {
        if let Some(parent) = link.member.parent() {
            fs::create_dir_all(root.join(parent))?;
        }
    }
    for link in links.into_iter().filter(|link| link.symbolic) {
        let resolved = root.join(relative_link(&link.member, &link.target)?);
        symlink(&link.target, &root.join(&link.member), &resolved)?;
    }
    Ok(())
}

fn unpack_tar(reader: impl Read, root: &Path) -> io::Result<()> {
    let mut archive = tar::Archive::new(reader);
    let mut links = Vec::new();
    for entry in archive.entries()? {
        let mut entry = entry?;
        let path = relative_member(&entry.path()?)?;
        let kind = entry.header().entry_type();
        if kind.is_dir() {
            fs::create_dir_all(root.join(path))?;
        } else if path.as_os_str().is_empty() {
            return Err(invalid("Archive entry has no file name"));
        } else if kind.is_file() || kind.is_contiguous() || kind.is_gnu_sparse() {
            let mode = entry.header().mode().ok();
            let modified = entry
                .header()
                .mtime()
                .ok()
                .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
            output_file(&mut entry, &root.join(path), modified, mode)?;
        } else if kind.is_symlink() || kind.is_hard_link() {
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid("Archive link has no target"))?
                .into_owned();
            links.push(Link {
                member: path,
                target,
                symbolic: kind.is_symlink(),
            });
        } else {
            return Err(invalid("The archive contains an unsupported special file"));
        }
    }
    // Read the compressed stream's trailer as well as the tar entries.
    io::copy(&mut archive.into_inner(), &mut io::sink())?;
    add_links(root, links)
}

fn zip_legacy_encoding(locale: &str) -> Option<&'static Encoding> {
    let locale = locale.to_ascii_lowercase();
    let language = locale.split('-').next();
    match language {
        Some("zh")
            if locale.contains("-hant")
                || locale.contains("-tw")
                || locale.contains("-hk")
                || locale.contains("-mo") =>
        {
            Some(BIG5)
        }
        Some("zh") => Some(GB18030),
        Some("ja") => Some(SHIFT_JIS),
        Some("ko") => Some(EUC_KR),
        _ => None,
    }
}

fn unpack_zip(
    reader: impl Read + Seek,
    root: &Path,
    legacy: Option<&'static Encoding>,
) -> io::Result<()> {
    let mut archive = zip::ZipArchive::new(reader).map_err(io::Error::other)?;
    let mut links = Vec::new();
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index).map_err(io::Error::other)?;
        let native_name = entry.name().map_err(io::Error::other)?;
        let raw = entry.name_raw();
        let legacy_name = if std::str::from_utf8(raw).is_err()
            && !entry
                .extra_data_fields()
                .any(|field| matches!(field, zip::ExtraField::UnicodePath(_)))
        {
            legacy.and_then(|encoding| {
                encoding.decode_without_bom_handling_and_without_replacement(raw)
            })
        } else {
            None
        };
        let name = legacy_name.as_deref().unwrap_or(&native_name);
        let path = relative_member(Path::new(name))?;
        if name.ends_with(['/', '\\'])
            || entry
                .unix_mode()
                .is_some_and(|mode| mode & 0o170000 == 0o040000)
        {
            fs::create_dir_all(root.join(path))?;
        } else if path.as_os_str().is_empty() {
            return Err(invalid("Archive entry has no file name"));
        } else if entry.is_symlink() {
            let mut target = String::new();
            (&mut entry).take(65_537).read_to_string(&mut target)?;
            if target.len() > 65_536 {
                return Err(invalid("An archive link target is too long"));
            }
            links.push(Link {
                member: path,
                target: target.into(),
                symbolic: true,
            });
        } else {
            let mode = entry.unix_mode();
            if mode.is_some_and(|mode| !matches!(mode & 0o170000, 0 | 0o100000)) {
                return Err(invalid("The archive contains an unsupported special file"));
            }
            let modified = entry
                .last_modified()
                .and_then(|time| NaiveDateTime::try_from(time).ok())
                .and_then(|time| Local.from_local_datetime(&time).earliest())
                .map(SystemTime::from);
            output_file(&mut entry, &root.join(path), modified, mode)?;
        }
    }
    add_links(root, links)
}

pub(crate) fn extract(
    archive: &Path,
    directory: &Path,
    legacy: Option<&'static Encoding>,
) -> io::Result<()> {
    let filename = archive
        .file_name()
        .and_then(OsStr::to_str)
        .ok_or_else(|| invalid("Archive path has no file name"))?;
    let (kind, stem) = detect(filename).ok_or_else(|| invalid("Unsupported archive type"))?;
    let archive = fs::canonicalize(archive)?;
    let info = fs::metadata(&archive)?;
    if !info.is_file() {
        return Err(invalid("The archive must be a regular file"));
    }
    let expires = Instant::now() + deadline(info.len());
    let destination = fs::canonicalize(directory)?;
    let stage = tempfile::Builder::new()
        .prefix(".netcatty-extract-")
        .tempdir_in(&destination)?;
    let files = stage.path().join("files");
    fs::create_dir(&files)?;
    let read = BufReader::new(File::open(&archive)?);
    match kind {
        Kind::Zip => unpack_zip(
            Deadline {
                reader: read,
                expires,
            },
            &files,
            legacy,
        )?,
        Kind::Gzip | Kind::Bzip2 | Kind::Xz => {
            let base = relative_member(Path::new(stem))?;
            if base.as_os_str().is_empty() {
                return Err(invalid("The decompressed file has no file name"));
            }
            let reader = decoder(
                Deadline {
                    reader: read,
                    expires,
                },
                kind,
            )?;
            let mut reader = Deadline { reader, expires };
            output_file(&mut reader, &files.join(base), None, None)?;
        }
        _ => {
            let reader = decoder(
                Deadline {
                    reader: read,
                    expires,
                },
                kind,
            )?;
            unpack_tar(Deadline { reader, expires }, &files)?;
        }
    }
    publish::install(stage, &files, &destination, &archive)
}

#[tauri::command]
pub async fn extract_local_archive(
    window: WebviewWindow,
    path: PathBuf,
    locale: Option<String>,
) -> Result<Value, String> {
    tauri::async_runtime::spawn_blocking(move || {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        extract(
            &path,
            parent,
            locale.as_deref().and_then(zip_legacy_encoding),
        )
        .map_err(|error| error.to_string())?;
        Ok(json!({ "success": true }))
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_gzip_and_keeps_previous_content_on_decompression_error() {
        use std::io::Write;
        let fixture = tempfile::tempdir().unwrap();
        let input = fixture.path().join("文件.txt.gz");
        let output = fixture.path().join("文件.txt");
        fs::write(&output, "previous").unwrap();
        fs::write(&input, b"broken").unwrap();
        assert!(extract(&input, fixture.path(), None).is_err());
        assert_eq!(fs::read_to_string(&output).unwrap(), "previous");
        let mut encoder = flate2::write::GzEncoder::new(
            File::create(&input).unwrap(),
            flate2::Compression::default(),
        );
        encoder.write_all("内容".as_bytes()).unwrap();
        encoder.finish().unwrap();
        extract(&input, fixture.path(), None).unwrap();
        assert_eq!(fs::read_to_string(&output).unwrap(), "内容");
    }

    #[test]
    fn validates_member_and_link_locations() {
        assert_eq!(
            relative_member(Path::new("./dir/data")).unwrap(),
            PathBuf::from("dir/data")
        );
        assert!(relative_member(Path::new("../other")).is_err());
        assert_eq!(
            relative_link(Path::new("dir/link"), Path::new("../data")).unwrap(),
            PathBuf::from("data")
        );
        assert!(relative_link(Path::new("link"), Path::new("../data")).is_err());
    }
}
