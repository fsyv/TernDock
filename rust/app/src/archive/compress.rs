use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use flate2::{Compression, write::GzEncoder};
use tar::{Builder, EntryType, Header};
use tempfile::TempDir;

use super::{invalid, link_or_reparse};

struct Contents<'a, Check> {
    reader: io::Take<BufReader<File>>,
    bytes: &'a mut u64,
    check: &'a mut Check,
}

impl<Check: FnMut(u64) -> io::Result<()>> Read for Contents<'_, Check> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        (self.check)(*self.bytes)?;
        if self.reader.limit() == 0 || buffer.is_empty() {
            return Ok(0);
        }
        let length = self.reader.read(buffer)?;
        if length == 0 {
            return Err(invalid("A file shrank during compression"));
        }
        *self.bytes += length as u64;
        Ok(length)
    }
}

pub(crate) fn create(
    folder: &Path,
    name: &str,
    mut check: impl FnMut(u64) -> io::Result<()>,
) -> io::Result<(TempDir, PathBuf, u64)> {
    let folder = fs::canonicalize(folder)?;
    if !folder.is_dir() {
        return Err(invalid("Compressed upload needs a local directory"));
    }
    check(0)?;
    let scratch = tempfile::Builder::new()
        .prefix("netcatty-compress-")
        .tempdir()?;
    let path = scratch.path().join("archive.tar.gz");
    let mut archive = File::create_new(&path)?;
    let skip = fs::canonicalize(scratch.path())?;
    let encoder = GzEncoder::new(BufWriter::new(&mut archive), Compression::default());
    let mut builder = Builder::new(encoder);
    let root = PathBuf::from(name);
    builder.append_dir(&root, &folder)?;
    let mut directories = vec![(root, fs::read_dir(folder)?)];
    let mut bytes = 0;
    while let Some((parent, entries)) = directories.last_mut() {
        check(bytes)?;
        let Some(entry) = entries.next().transpose()? else {
            directories.pop();
            continue;
        };
        let disk = entry.path();
        let file_name = entry.file_name();
        let file_text = file_name.to_string_lossy();
        if disk == skip
            || file_text.starts_with("._")
            || matches!(
                file_text.as_ref(),
                ".DS_Store" | ".Spotlight-V100" | ".Trashes"
            )
        {
            continue;
        }
        let relative = parent.join(file_name);
        let metadata = fs::symlink_metadata(&disk)?;
        if link_or_reparse(&metadata) {
            let mut header = Header::new_gnu();
            header.set_metadata(&metadata);
            header.set_size(0);
            header.set_entry_type(EntryType::Symlink);
            builder.append_link(&mut header, &relative, fs::read_link(&disk)?)?;
        } else if metadata.is_dir() {
            builder.append_dir(&relative, &disk)?;
            directories.push((relative, fs::read_dir(&disk)?));
        } else if metadata.is_file() {
            let file = File::open(&disk)?;
            let metadata = file.metadata()?;
            let mut header = Header::new_gnu();
            header.set_metadata(&metadata);
            builder.append_data(
                &mut header,
                relative,
                Contents {
                    reader: BufReader::with_capacity(128 * 1024, file).take(metadata.len()),
                    bytes: &mut bytes,
                    check: &mut check,
                },
            )?;
        }
    }
    check(bytes)?;
    let mut writer = builder.into_inner()?.finish()?;
    writer.flush()?;
    drop(writer);
    archive.sync_all()?;
    let size = archive.metadata()?.len();
    Ok((scratch, path, size))
}
