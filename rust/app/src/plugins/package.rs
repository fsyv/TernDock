mod brand_icon;
pub(super) mod delta;
mod manifest;
mod native;
mod paths;

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::Arc;

use ring::digest::{Context, SHA256, digest};
use serde::Serialize;
use serde_json::Value;
use zip::{ZipArchive, unstable::read::ZipIterable};

pub(crate) use manifest::{
    API_VERSION, Compatibility, check_compatibility, contract_schema, runtime_kind, validate_shape,
};
pub(crate) use manifest::validate_setting_value;
use paths::{PathRegistry, safe_path};

pub(crate) fn validate_brand_icon(bytes: &[u8], path: &str) -> Result<(), String> {
    brand_icon::dimensions(bytes, path).map(|_| ())
}

const ARCHIVE_BYTES: u64 = 100 * 1024 * 1024;
const UNCOMPRESSED_BYTES: u64 = 250 * 1024 * 1024;
const FILE_BYTES: u64 = 50 * 1024 * 1024;
const MANIFEST_BYTES: u64 = 1024 * 1024;
const FILE_COUNT: usize = 5_000;
const MANIFEST_PATH: &str = "netcatty.plugin.json";

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Inspection {
    pub manifest: Value,
    pub archive_sha256: String,
    pub content_sha256: String,
    pub file_count: usize,
    pub uncompressed_bytes: u64,
    pub file_hashes: BTreeMap<String, String>,
}

#[derive(Clone, Debug)]
pub(crate) struct VerifiedPackage {
    pub inspection: Inspection,
    bytes: Arc<[u8]>,
    index: ZipArchive<Cursor<Arc<[u8]>>>,
}

impl VerifiedPackage {
    pub(crate) fn read_file(&self, path: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
        let mut index = self.index.clone();
        read_file(&mut index, path, max_bytes as u64)
    }

    pub(super) fn archive_bytes(&self) -> &[u8] {
        &self.bytes
    }
}

struct Entry {
    size: u64,
    mode: u32,
    digest: ring::digest::Digest,
}

pub(crate) fn inspect(path: &Path) -> Result<VerifiedPackage, String> {
    from_bytes(read_archive(path)?.into())
}

pub(super) fn read_archive(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = fs::symlink_metadata(path).map_err(|error| error.to_string())?;
    if !metadata.is_file() {
        return Err("Plugin archive is not a regular file".into());
    }
    if metadata.len() > ARCHIVE_BYTES {
        return Err(format!("Plugin archive exceeds {ARCHIVE_BYTES} bytes"));
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)
        .map_err(|error| error.to_string())?
        .take(ARCHIVE_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| error.to_string())?;
    if bytes.len() as u64 > ARCHIVE_BYTES {
        return Err(format!("Plugin archive exceeds {ARCHIVE_BYTES} bytes"));
    }
    Ok(bytes)
}

pub(super) fn from_bytes(bytes: Arc<[u8]>) -> Result<VerifiedPackage, String> {
    if bytes.len() as u64 > ARCHIVE_BYTES {
        return Err(format!("Plugin archive exceeds {ARCHIVE_BYTES} bytes"));
    }
    // Read the declared count before ZipArchive allocates its index.
    let invalid_archive = |_| "Incomplete or invalid plugin archive".to_owned();
    let bounds = ZipIterable::try_new(Cursor::new(bytes.as_ref()), Default::default())
        .map_err(invalid_archive)?;
    if bounds.len() > FILE_COUNT {
        return Err(format!("Plugin package exceeds {FILE_COUNT} files"));
    }
    let mut index =
        ZipArchive::new(Cursor::new(bytes.clone())).map_err(invalid_archive)?;
    if index.metadata().has_duplicate_names() || index.len() != bounds.len() {
        return Err("Duplicate or ambiguous ZIP entries".into());
    }
    let mut entries = BTreeMap::new();
    let mut registry = PathRegistry::default();
    let mut total = 0u64;
    let mut chunk = vec![0; 64 * 1024];
    for number in 0..index.len() {
        let mut file = index.by_index(number).map_err(invalid_archive)?;
        let path = std::str::from_utf8(file.name_raw())
            .map_err(|_| "ZIP central entry name is not canonical UTF-8".to_owned())?
            .to_owned();
        registry.add(&path)?;
        if file.name().map_err(|error| error.to_string())? != path {
            return Err(format!(
                "ZIP central entry name is not canonical UTF-8: {path}"
            ));
        }
        let size = file.size();
        let mode = file.external_attributes() >> 16;
        validate_headers(&bytes, &file, &path)?;
        if !matches!(mode & 0o170000, 0 | 0o100000) || file.is_dir() {
            return Err(format!("Only regular files are allowed: {path}"));
        }
        if size > FILE_BYTES {
            return Err(format!("Plugin file exceeds size limit: {path}"));
        }
        if path == MANIFEST_PATH && size > MANIFEST_BYTES {
            return Err(format!("Plugin manifest exceeds {MANIFEST_BYTES} bytes"));
        }
        total += size;
        if total > UNCOMPRESSED_BYTES {
            return Err("Plugin package exceeds the uncompressed size limit".into());
        }
        let mut digest = Context::new(&SHA256);
        let mut remaining = size;
        loop {
            let count = file
                .read(&mut chunk)
                .map_err(|error| format!("{path}: {error}"))?;
            if count == 0 {
                break;
            }
            remaining = remaining
                .checked_sub(count as u64)
                .ok_or_else(|| format!("ZIP entry integrity check failed: {path}"))?;
            digest.update(&chunk[..count]);
        }
        if remaining != 0 {
            return Err(format!("ZIP entry integrity check failed: {path}"));
        }
        entries.insert(
            path,
            Entry {
                size,
                mode,
                digest: digest.finish(),
            },
        );
    }
    if !entries.contains_key(MANIFEST_PATH) {
        return Err("Plugin package is missing netcatty.plugin.json".into());
    }
    let manifest = manifest::parse(&read_file(&mut index, MANIFEST_PATH, MANIFEST_BYTES)?)?;
    if manifest["main"].get("native").is_some() {
        runtime_kind(&manifest)?;
        let signature = read_file(&mut index, "signature.ed25519", 64)
            .map_err(|_| "桌面扩展缺少有效签名，已停止安装")?;
        native::verify(&manifest, &entries, &signature)
            .map_err(|_| "桌面扩展签名或文件校验失败。请从可信来源重新获取安装包。")?;
    }
    let companions = manifest::companions(&manifest);
    verify_manifest_assets(&manifest, &companions, &entries, &mut index)?;
    let mut content = Context::new(&SHA256);
    content.update(b"netcatty-plugin-content-v1\0");
    let file_hashes = entries
        .iter()
        .map(|(path, entry)| {
            content.update(&(path.len() as u32).to_be_bytes());
            content.update(&entry.size.to_be_bytes());
            content.update(&[u8::from(companions.contains_key(path.as_str()))]);
            content.update(path.as_bytes());
            content.update(entry.digest.as_ref());
            (path.clone(), hex(entry.digest.as_ref()))
        })
        .collect();
    Ok(VerifiedPackage {
        inspection: Inspection {
            manifest,
            archive_sha256: hex(digest(&SHA256, &bytes).as_ref()),
            content_sha256: hex(content.finish().as_ref()),
            file_count: entries.len(),
            uncompressed_bytes: total,
            file_hashes,
        },
        bytes,
        index,
    })
}

fn read_file<R: Read + std::io::Seek>(
    index: &mut ZipArchive<R>,
    path: &str,
    max: u64,
) -> Result<Vec<u8>, String> {
    safe_path(path)?;
    let file = index
        .by_name(path)
        .map_err(|error| format!("{path}: {error}"))?;
    let size = file.size();
    if size > max {
        return Err(format!("Plugin file exceeds size limit: {path}"));
    }
    let mut contents = Vec::with_capacity(size as usize);
    file.take(size + 1)
        .read_to_end(&mut contents)
        .map_err(|error| format!("{path}: {error}"))?;
    if contents.len() as u64 != size {
        return Err(format!("ZIP entry integrity check failed: {path}"));
    }
    Ok(contents)
}

fn validate_headers<R: Read>(
    bytes: &[u8],
    file: &zip::read::ZipFile<'_, R>,
    path: &str,
) -> Result<(), String> {
    let bad_header = || format!("Invalid ZIP header: {path}");
    let central =
        header(bytes, file.central_header_start(), 46, b"PK\x01\x02").ok_or_else(bad_header)?;
    let local = header(bytes, file.header_start(), 30, b"PK\x03\x04").ok_or_else(bad_header)?;
    let flags = le16(central, 8);
    if flags & 0x0800 == 0 {
        return Err(format!("ZIP entry name must use UTF-8 encoding: {path}"));
    }
    if flags & 1 != 0 {
        return Err(format!("Encrypted ZIP entries are not allowed: {path}"));
    }
    if flags & 8 != 0 {
        return Err(format!("ZIP data descriptors are not allowed: {path}"));
    }
    if !matches!(le16(central, 10), 0 | 8) {
        return Err(format!("Unsupported ZIP compression method: {path}"));
    }
    if le16(local, 6) != flags || local[8..10] != central[10..12] {
        return Err(format!(
            "ZIP local and central entry options differ: {path}"
        ));
    }
    let local_name_start = file.header_start() as usize + 30;
    let local_name = bytes.get(local_name_start..local_name_start + usize::from(le16(local, 26)));
    if local_name != Some(file.name_raw()) {
        return Err(format!("ZIP local and central entry names differ: {path}"));
    }
    if le32(local, 14) != file.crc32()
        || u64::from(le32(local, 18)) != file.compressed_size()
        || u64::from(le32(local, 22)) != file.size()
    {
        return Err(format!(
            "ZIP local and central integrity metadata differ: {path}"
        ));
    }
    if file
        .data_start()
        .and_then(|offset| offset.checked_add(file.compressed_size()))
        .is_none_or(|end| end > file.central_header_start())
    {
        return Err(bad_header());
    }
    Ok(())
}

fn header<'a>(bytes: &'a [u8], offset: u64, size: usize, signature: &[u8]) -> Option<&'a [u8]> {
    let offset = usize::try_from(offset).ok()?;
    let header = bytes.get(offset..offset.checked_add(size)?)?;
    header.starts_with(signature).then_some(header)
}

fn le16(bytes: &[u8], start: usize) -> u16 {
    u16::from_le_bytes(bytes[start..start + 2].try_into().unwrap())
}

fn le32(bytes: &[u8], start: usize) -> u32 {
    u32::from_le_bytes(bytes[start..start + 4].try_into().unwrap())
}

fn verify_manifest_assets<R: Read + std::io::Seek>(
    manifest: &Value,
    companions: &BTreeMap<&str, &str>,
    entries: &BTreeMap<String, Entry>,
    index: &mut ZipArchive<R>,
) -> Result<(), String> {
    for (path, entry) in entries {
        let extension = path
            .rsplit('/')
            .next()
            .and_then(|name| name.rsplit_once('.'))
            .map(|(_, ext)| ext.to_ascii_lowercase());
        if (entry.mode & 0o111 != 0
            || matches!(
                extension.as_deref(),
                Some("bat" | "cmd" | "com" | "exe" | "ps1")
            ))
            && !companions.contains_key(path.as_str())
            && !(manifest["main"]["native"].is_object()
                && matches!(path.as_str(), "client.exe" | "client" | "host-setup.exe" | "broker.exe"))
        {
            return Err(format!(
                "Executable file is not declared as a companion: {path}"
            ));
        }
    }
    for path in manifest::resource_paths(manifest) {
        safe_path(path)?;
        if !entries.contains_key(path) {
            return Err(format!(
                "Manifest references a missing package file: {path}"
            ));
        }
    }
    for path in manifest::icon_paths(&manifest["icon"]) {
        let icon = read_file(index, path, brand_icon::MAX_BYTES)?;
        brand_icon::dimensions(&icon, path)?;
    }
    for (path, expected) in companions {
        safe_path(path)?;
        let entry = entries
            .get(*path)
            .ok_or_else(|| format!("Manifest references a missing companion: {path}"))?;
        if hex(entry.digest.as_ref()) != *expected {
            return Err(format!("Companion SHA-256 mismatch: {path}"));
        }
    }
    Ok(())
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    const HEX: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes.iter().copied() {
        out.push(char::from(HEX[(byte >> 4) as usize]));
        out.push(char::from(HEX[(byte & 15) as usize]));
    }
    out
}

#[cfg(test)]
#[test]
fn truncated_archive_reports_import_error_without_zip_internals() {
    let mut bytes = vec![0; 8192];
    bytes[..4].copy_from_slice(b"PK\x03\x04");
    assert_eq!(from_bytes(bytes.into()).unwrap_err(), "Incomplete or invalid plugin archive");
}
