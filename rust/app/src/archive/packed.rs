use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use super::{Kind, decoder, invalid, output_file, publish, relative_member, validate_name};

const MAX_ENTRIES: usize = 1_000_000;

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryType {
    Directory,
    File,
    Link,
}

struct CheckedReader<R, C> {
    reader: R,
    check: C,
    read: u64,
    tail: [u8; 1024],
}

impl<R: Read, C: Fn() -> bool> Read for CheckedReader<R, C> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        if (self.check)() {
            // Use a non-retryable I/O error. Read::read_exact retries Interrupted.
            return Err(io::Error::other("Packed download cancelled"));
        }
        let count = self.reader.read(bytes)?;
        self.read += count as u64;
        let trailing = self.tail.len().min(count);
        self.tail.rotate_left(trailing);
        let start = self.tail.len() - trailing;
        self.tail[start..].copy_from_slice(&bytes[count - trailing..count]);
        Ok(count)
    }
}

pub(crate) fn selection(names: &[String]) -> io::Result<Option<HashSet<String>>> {
    if names.is_empty() || names.len() > 1000 {
        return Err(invalid("Invalid packed download selection"));
    }
    let mut selected = HashSet::new();
    for name in names {
        if name.is_empty() || matches!(name.as_str(), "." | "..") || name.contains(['/', '\0']) {
            return Err(invalid("Invalid packed download name"));
        }
        if !selected.insert(name.clone()) {
            return Err(invalid("Duplicate packed download name"));
        }
    }
    if names.iter().any(|name| unsupported_text(name)) {
        return Ok(None);
    }
    for name in names {
        validate_name(name.as_ref())?;
    }
    Ok(Some(selected))
}

fn unsupported_text(text: &str) -> bool {
    text.contains(['\\', '\u{fffd}']) || text.chars().any(char::is_control)
}

fn check_symlink(relative: &Path, target: &Path, selected: &HashSet<String>) -> io::Result<bool> {
    use std::path::Component;

    let text = target.to_string_lossy();
    if text.is_empty() || text.contains('\0') {
        return Err(invalid("Invalid packed symbolic link"));
    }
    let parent = relative.parent().expect("normalized path has no prefix");
    if parent.as_os_str().is_empty() {
        return Ok(false);
    }
    if target.has_root()
        || text.as_bytes().get(1) == Some(&b':')
        || (cfg!(windows) && unsupported_text(&text))
    {
        return Err(invalid("Packed symbolic link leaves its selected files"));
    }
    let mut resolved = parent.to_path_buf();
    let mut has_parent_component = false;
    for part in target.components() {
        match part {
            Component::CurDir => {}
            Component::Normal(name) => resolved.push(name),
            Component::ParentDir if resolved.pop() => has_parent_component = true,
            _ => return Err(invalid("Packed symbolic link leaves its selected files")),
        }
    }
    member(&resolved, selected)?;
    Ok(cfg!(unix) && !has_parent_component && !unsupported_text(&text))
}

fn member(raw: &Path, selected: &HashSet<String>) -> io::Result<PathBuf> {
    let path = relative_member(raw)?;
    if path.as_os_str().len() > 16_384 {
        return Err(invalid("Packed archive path is too long"));
    }
    if path
        .iter()
        .next()
        .and_then(|root| root.to_str())
        .is_none_or(|root| !selected.contains(root))
    {
        return Err(invalid(
            "Archive contains an entry outside the selected files",
        ));
    }
    Ok(path)
}

pub(crate) fn unpack(
    input: &Path,
    root: &Path,
    gzip: bool,
    selected: &HashSet<String>,
    is_cancelled: impl Fn() -> bool,
) -> io::Result<bool> {
    let reader = decoder(
        BufReader::new(File::open(input)?),
        if gzip { Kind::TarGzip } else { Kind::Tar },
    )?;
    let mut archive = tar::Archive::new(CheckedReader {
        reader,
        check: is_cancelled,
        read: 0,
        tail: [0; 1024],
    });
    let mut entries = HashMap::new();
    let mut requires_regular_download = false;
    let mut minimum_length = 1024;
    for entry in archive.entries()? {
        let mut entry = entry?;
        minimum_length = entry
            .size()
            .checked_next_multiple_of(512)
            .and_then(|size| entry.raw_file_position().checked_add(size))
            .and_then(|end| end.checked_add(1024))
            .ok_or_else(|| invalid("Packed archive entry size is too large"))?;
        let unsupported_name = unsupported_text(&String::from_utf8_lossy(&entry.path_bytes()));
        let relative = member(&entry.path()?, selected)?;
        if entries.len() >= MAX_ENTRIES || entries.contains_key(&relative) {
            return Err(invalid("Duplicate or excessive packed archive entries"));
        }
        let parent = relative.parent().expect("normalized path has no prefix");
        let root_entry = parent.as_os_str().is_empty();
        if !root_entry && entries.get(parent) != Some(&EntryType::Directory) {
            return Err(invalid(
                "Packed archive entry is missing its parent directory",
            ));
        }
        if unsupported_name {
            requires_regular_download = true;
        }
        let destination = root.join(&relative);
        let kind = entry.header().entry_type();
        let record = if kind.is_file() || kind.is_contiguous() {
            let size = entry.size();
            let count = if requires_regular_download {
                io::copy(&mut entry, &mut io::sink())?
            } else {
                let modified = entry
                    .header()
                    .mtime()
                    .ok()
                    .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
                let permissions = entry.header().mode().ok().map(|mode| 0o600 | mode & 0o177);
                output_file(&mut entry, &destination, modified, permissions)?;
                fs::metadata(destination)?.len()
            };
            if count != size {
                return Err(invalid("Incomplete packed archive file"));
            }
            EntryType::File
        } else if entry.size() != 0 {
            return Err(invalid(
                "Invalid data on a packed archive directory or link",
            ));
        } else if kind.is_dir() {
            if !requires_regular_download {
                fs::create_dir(destination)?;
            }
            EntryType::Directory
        } else if kind.is_hard_link() {
            let link = entry
                .link_name()?
                .ok_or_else(|| invalid("Packed hard link has no target"))?;
            let target = member(&link, selected)?;
            if entries.get(&target) != Some(&EntryType::File) {
                return Err(invalid(
                    "Packed hard link does not refer to an earlier file",
                ));
            }
            if !requires_regular_download {
                fs::hard_link(root.join(target), destination)?;
            }
            EntryType::File
        } else if kind.is_symlink() {
            let target = entry
                .link_name()?
                .ok_or_else(|| invalid("Packed symbolic link has no target"))?;
            if !check_symlink(&relative, &target, selected)? {
                requires_regular_download = true;
            }
            #[cfg(unix)]
            if !requires_regular_download {
                std::os::unix::fs::symlink(target, destination)?;
            }
            EntryType::Link
        } else {
            return Err(invalid("Unsupported special file in packed archive"));
        };
        entries.insert(relative, record);
    }
    let mut reader = archive.into_inner();
    io::copy(&mut reader, &mut io::sink())?;
    if reader.read < minimum_length
        || !reader.read.is_multiple_of(512)
        || reader.tail != [0; 1024]
        || selected
            .iter()
            .any(|name| !entries.contains_key(Path::new(name)))
    {
        return Err(invalid("Incomplete packed archive"));
    }
    Ok(!requires_regular_download)
}

pub(crate) fn publish_new(root: &Path, destination: &Path) -> io::Result<()> {
    publish::install_new(root, destination)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_trailer_and_publishes_nested_files_without_replacing_existing_ones() {
        let fixture = tempfile::tempdir().unwrap();
        let source = fixture.path().join("source");
        let stage = fixture.path().join("stage");
        let destination = fixture.path().join("destination");
        for path in [&source, &stage, &destination] {
            fs::create_dir(path).unwrap();
        }
        fs::create_dir(source.join("empty")).unwrap();
        fs::write(source.join("文件.txt"), "content").unwrap();

        let mut builder = tar::Builder::new(Vec::new());
        builder.append_dir_all("目录", source).unwrap();
        let mut bytes = builder.into_inner().unwrap();
        let input = fixture.path().join("input.tar");
        let selected = HashSet::from(["目录".to_owned()]);
        fs::write(&input, &bytes).unwrap();
        assert!(unpack(&input, &stage, false, &selected, || false).unwrap());
        publish_new(&stage, &destination).unwrap();
        let existing = destination.join("目录/文件.txt");
        assert_eq!(fs::read_to_string(&existing).unwrap(), "content");
        assert!(destination.join("目录/empty").is_dir());
        fs::write(&existing, "other").unwrap();
        assert_eq!(
            publish_new(&stage, &destination).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert_eq!(fs::read_to_string(existing).unwrap(), "other");

        bytes.truncate(bytes.len() - 512);
        fs::write(&input, bytes).unwrap();
        let restage = fixture.path().join("restage");
        fs::create_dir(&restage).unwrap();
        assert!(unpack(&input, &restage, false, &selected, || false).is_err());
    }
}
