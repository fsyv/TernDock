use std::{
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    ops::Range,
    path::Path,
    process::{Command, Stdio},
};

use tempfile::NamedTempFile;

const SEGMENT: u64 = 0x18538067;
const INFO: u64 = 0x1549a966;
const CLUSTER: u64 = 0x1f43b675;
const TIMESTAMP_SCALE: u64 = 0x2ad7b1;
const DURATION: u64 = 0x4489;
const VOID: u64 = 0xec;
const PROBE_BYTES: u64 = 64 * 1024;

struct Element {
    id: u64,
    size_start: usize,
    data_start: usize,
    size: Option<u64>,
}

impl Element {
    fn size_width(&self) -> usize {
        self.data_start - self.size_start
    }

    fn data_end(&self) -> Option<usize> {
        self.data_start
            .checked_add(usize::try_from(self.size?).ok()?)
    }
}

fn unsigned(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0u64, |value, byte| (value << 8) | u64::from(*byte))
}

fn variable_integer(bytes: &[u8], offset: usize, limit: usize) -> Option<&[u8]> {
    let width = bytes.get(offset)?.leading_zeros() as usize + 1;
    (width <= limit).then_some(())?;
    bytes.get(offset..offset + width)
}

fn element(bytes: &[u8], offset: usize) -> Option<Element> {
    let id = variable_integer(bytes, offset, 4)?;
    let size_start = offset + id.len();
    let encoded = variable_integer(bytes, size_start, 8)?;
    let marker = 1 << (encoded.len() * 7);
    let value = unsigned(encoded) ^ marker;
    Some(Element {
        id: unsigned(id),
        size_start,
        data_start: size_start + encoded.len(),
        size: (value != marker - 1).then_some(value),
    })
}

fn find_element(bytes: &[u8], mut offset: usize, id: u64) -> Option<Element> {
    while let Some(current) = element(bytes, offset) {
        if current.id == id {
            return Some(current);
        }
        if current.id == CLUSTER {
            return None;
        }
        offset = current.data_end()?;
    }
    None
}

fn encode_size(value: u64, minimum: usize) -> Option<Vec<u8>> {
    let width = (minimum..=8).find(|width| value < (1u64 << (7 * width)) - 1)?;
    let encoded = (value | 1 << (width * 7)).to_be_bytes();
    Some(encoded[8 - width..].to_vec())
}

struct Patch {
    old: Range<usize>,
    data: Vec<u8>,
}

fn duration_patch(bytes: &[u8], duration_ms: f64) -> Option<Patch> {
    if bytes.len() < 12 {
        return None;
    }
    let segment = find_element(bytes, 0, SEGMENT)?;
    let segment_limit = segment.data_end().unwrap_or(bytes.len()).min(bytes.len());
    let info = find_element(bytes.get(..segment_limit)?, segment.data_start, INFO)?;
    let info_end = info.data_end()?;
    let children = bytes.get(..info_end)?;
    let mut offset = info.data_start;
    let mut scale = 1_000_000u64;
    let mut duration = None;
    let mut padding = None;
    while offset < info_end {
        let child = element(children, offset)?;
        let end = child.data_end()?;
        let data = children.get(child.data_start..end)?;
        match child.id {
            TIMESTAMP_SCALE if (1..=8).contains(&data.len()) => {
                let value = unsigned(data);
                if value > 0 {
                    scale = value;
                }
            }
            DURATION if matches!(data.len(), 4 | 8) => duration = Some(child.data_start..end),
            VOID if end - offset >= 11 && padding.is_none() => padding = Some(offset..end),
            _ => {}
        }
        offset = end;
    }

    let ticks = duration_ms * 1_000_000.0 / scale as f64;
    if let Some(old) = duration {
        let data = if old.len() == 4 {
            (ticks as f32).to_be_bytes().to_vec()
        } else {
            ticks.to_be_bytes().to_vec()
        };
        return Some(Patch { old, data });
    }

    let mut duration = vec![0x44, 0x89, 0x88];
    duration.extend_from_slice(&ticks.to_be_bytes());
    if let Some(old) = padding {
        let remaining = old.len() - duration.len();
        if remaining == 0 {
            return Some(Patch {
                old,
                data: duration,
            });
        }
        // The remaining bytes must hold a complete Void element.
        for width in 1..=8 {
            let Some(payload) = remaining.checked_sub(1 + width) else {
                break;
            };
            if let Some(size) = encode_size(payload as u64, width)
                && size.len() == width
            {
                duration.push(VOID as u8);
                duration.extend_from_slice(&size);
                duration.resize(old.len(), 0);
                return Some(Patch {
                    old,
                    data: duration,
                });
            }
        }
    }

    let info_size = encode_size(info.size? + duration.len() as u64, info.size_width())?;
    let growth = duration.len() + info_size.len() - info.size_width();
    let mut data = Vec::new();
    let start = if let Some(segment_size) = segment.size {
        data.extend_from_slice(&encode_size(
            segment_size + growth as u64,
            segment.size_width(),
        )?);
        data.extend_from_slice(bytes.get(segment.data_start..info.size_start)?);
        segment.size_start
    } else {
        info.size_start
    };
    data.extend_from_slice(&info_size);
    data.extend_from_slice(bytes.get(info.data_start..info_end)?);
    data.extend_from_slice(&duration);
    Some(Patch {
        old: start..info_end,
        data,
    })
}

/// Chromium MediaRecorder leaves Info.Duration unset. Rewrite only the bounded
/// metadata prefix and stream the clusters into a private file if it grows.
pub(super) fn patch_duration(
    file: &mut File,
    directory: &Path,
    duration_ms: f64,
) -> io::Result<Option<NamedTempFile>> {
    if !duration_ms.is_finite() || duration_ms <= 0.0 {
        return Ok(None);
    }
    file.seek(SeekFrom::Start(0))?;
    let mut header = Vec::new();
    file.take(PROBE_BYTES).read_to_end(&mut header)?;
    let Some(patch) = duration_patch(&header, duration_ms) else {
        return Ok(None);
    };
    if patch.old.len() == patch.data.len() {
        file.seek(SeekFrom::Start(patch.old.start as u64))?;
        file.write_all(&patch.data)?;
        return Ok(None);
    }

    let mut output = tempfile::Builder::new()
        .prefix(super::store::DURATION_PREFIX)
        .suffix(".webm.part.dur")
        .tempfile_in(directory)?;
    output.write_all(&header[..patch.old.start])?;
    output.write_all(&patch.data)?;
    file.seek(SeekFrom::Start(patch.old.end as u64))?;
    io::copy(file, &mut output)?;
    Ok(Some(output))
}

/// WebViews with an MP4-only MediaRecorder still export the original WebM format.
pub(super) fn normalize_mp4(
    file: &mut File,
    source: &Path,
    directory: &Path,
) -> io::Result<Option<NamedTempFile>> {
    let mut signature = [0; 8];
    file.seek(SeekFrom::Start(0))?;
    match file.read_exact(&mut signature) {
        Ok(()) if signature[4..] == *b"ftyp" => {}
        Ok(()) => return Ok(None),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(error) => return Err(error),
    }
    let repaired = repair_fragment_headers(file, directory)?;
    let source = repaired.as_ref().map_or(source, NamedTempFile::path);
    let output = tempfile::Builder::new()
        .prefix(super::store::DURATION_PREFIX)
        .suffix(".webm.part.dur")
        .tempfile_in(directory)?;
    #[cfg(target_os = "macos")]
    let ffmpeg = crate::macos::ffmpeg(cfg!(target_arch = "aarch64"), crate::shell::executable)
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "Could not convert recording to WebM. Install FFmpeg with Homebrew or add it to PATH.",
            )
        })?;
    #[cfg(not(target_os = "macos"))]
    let ffmpeg = "ffmpeg";
    let mut command = Command::new(ffmpeg);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let result = command
        .args(["-nostdin", "-hide_banner", "-loglevel", "error", "-y"])
        .args(["-protocol_whitelist", "file", "-f", "mov", "-i"])
        .arg(source)
        .args([
            "-map",
            "0:v:0",
            "-map",
            "0:a:0?",
            "-c:v",
            "libvpx",
            "-deadline",
            "realtime",
            "-cpu-used",
            "5",
            "-crf",
            "24",
            "-b:v",
            "2500k",
            "-c:a",
            "libopus",
            "-b:a",
            "96k",
            "-f",
            "webm",
        ])
        .arg(output.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .output()
        .map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("Could not convert recording to WebM: {error}"),
            )
        })?;
    if !result.status.success() {
        let detail = String::from_utf8_lossy(&result.stderr);
        return Err(io::Error::other(format!(
            "Could not convert recording to WebM: {}",
            detail
                .lines()
                .rev()
                .find(|line| !line.is_empty())
                .unwrap_or_default()
        )));
    }
    Ok(Some(output))
}

fn repair_fragment_headers(file: &mut File, directory: &Path) -> io::Result<Option<NamedTempFile>> {
    const MAX_HEADER_BYTES: u64 = 2 * 1024 * 1024;
    let length = file.metadata()?.len();
    let mut position = 0u64;
    let mut last_header = Vec::new();
    let mut duplicates = Vec::new();
    while length.saturating_sub(position) >= 8 {
        file.seek(SeekFrom::Start(position))?;
        let mut header = [0u8; 8];
        file.read_exact(&mut header)?;
        let field = u32::from_be_bytes(header[..4].try_into().unwrap());
        let (size, header_size) = match field {
            0 => (length - position, 8),
            1 if length - position >= 16 => {
                let mut extended = [0u8; 8];
                file.read_exact(&mut extended)?;
                (u64::from_be_bytes(extended), 16)
            }
            size => (u64::from(size), 8),
        };
        if size < header_size || size > length - position {
            return Ok(None);
        }
        if matches!(&header[4..], b"ftyp" | b"moof") && size <= MAX_HEADER_BYTES {
            file.seek(SeekFrom::Start(position))?;
            let mut bytes = vec![0u8; size as usize];
            file.read_exact(&mut bytes)?;
            if last_header == bytes {
                duplicates.push(position..position + size);
            } else {
                last_header = bytes;
            }
        } else {
            last_header.clear();
        }
        position += size;
    }
    if duplicates.is_empty() {
        return Ok(None);
    }

    // Older GStreamer mp4mux can append the same header twice to a MediaRecorder
    // stream. Keep one copy so each fragment points at its own media data.
    let mut output = tempfile::Builder::new()
        .prefix(super::store::DURATION_PREFIX)
        .suffix(".webm.part.dur")
        .tempfile_in(directory)?;
    let mut start = 0;
    for duplicate in duplicates {
        file.seek(SeekFrom::Start(start))?;
        io::copy(&mut file.take(duplicate.start - start), &mut output)?;
        start = duplicate.end;
    }
    file.seek(SeekFrom::Start(start))?;
    io::copy(file, &mut output)?;
    Ok(Some(output))
}
