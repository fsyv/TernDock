use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::{Engine, engine::general_purpose::STANDARD};
use cap_fs_ext::{FollowSymlinks, MetadataExt, OpenOptionsFollowExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, File, Metadata, OpenOptions},
};
use ring::{
    digest::{SHA256, digest},
    hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::AppHandle;
use uuid::Uuid;
use zeroize::Zeroizing;

pub(super) const MAX_CHARS: usize = 4_000_000;
const MAX_BYTES: u64 = 8_000_000;
const MANIFEST_BYTES: u64 = 16_384;
const MAX_SESSION_COUNT: usize = 64;
const MAX_SESSION_CHARS: usize = 8_000_000;
const MAX_GLOBAL_COUNT: usize = 256;
const MAX_GLOBAL_CHARS: usize = 32_000_000;
const ORPHAN_AGE: Duration = Duration::from_secs(30 * 60);
const PERSISTED_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);
const KEY_FILE: &str = ".tool-output-signing-key";
const KEY_BYTES: u64 = 4_096;
const META_EXT: &str = ".meta.json";
const OWNERSHIP: &str = "_tool-output-";

pub(super) const STORAGE_ERROR: &str = "Secure local storage is unavailable.";
pub(super) const WRITE_LIMIT_ERROR: &str = "Tool output exceeds the temp-file limit.";
pub(super) const QUOTA_ERROR: &str = "Saved output was removed while enforcing storage limits.";

#[derive(Clone)]
pub(super) struct Record {
    pub(super) handle: String,
    pub(super) chat: String,
    pub(super) terminal: Option<String>,
    pub(super) chars: usize,
    accessed_at: f64,
}

pub(super) fn is_handle(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

pub(super) fn bounded(value: &str, max: usize) -> bool {
    !value.is_empty() && value.encode_utf16().count() <= max
}

impl Record {
    pub(super) fn parse(value: &Value) -> Option<Self> {
        let string = |field, max| value[field].as_str().filter(|value| bounded(value, max));
        if value["schemaVersion"].as_f64()? != 1.0 {
            return None;
        }
        let handle = string("handleId", 200).filter(|handle| is_handle(handle))?;
        let chat = string("chatSessionId", 512)?;
        string("capabilityId", 256)?;
        let terminal = if value["terminalSessionId"].is_null() {
            None
        } else {
            Some(string("terminalSessionId", 512)?.to_owned())
        };
        let chars = value["storedChars"].as_f64()?;
        let total = value["totalChars"].as_f64()?;
        if !(0.0..=MAX_CHARS as f64).contains(&chars)
            || chars.fract() != 0.0
            || !(chars..=9_007_199_254_740_991.0).contains(&total)
            || total.fract() != 0.0
            || value["preview"].as_str()?.encode_utf16().count() > 2000
            || value["storedAt"].as_f64()? <= 0.0
        {
            return None;
        }
        value["sourceTruncated"].as_bool()?;
        let accessed_at = value["accessedAt"].as_f64()?;
        (accessed_at > 0.0).then(|| Self {
            handle: handle.into(),
            chat: chat.into(),
            terminal,
            chars: chars as usize,
            accessed_at,
        })
    }

    fn expired(&self, now: u64) -> bool {
        now as f64 - self.accessed_at >= PERSISTED_AGE.as_millis() as f64
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct UnsignedManifest {
    record: Value,
    content_file: String,
    content_bytes: u64,
    content_sha256: String,
}

#[derive(Deserialize, Serialize)]
struct Manifest {
    #[serde(flatten)]
    unsigned: UnsignedManifest,
    signature: String,
}

pub(super) struct Entry {
    manifest: Manifest,
    pub(super) record: Record,
}

impl Entry {
    pub(super) fn content_file(&self) -> &str {
        &self.manifest.unsigned.content_file
    }

    pub(super) fn record_value(&self) -> &Value {
        &self.manifest.unsigned.record
    }
}

pub(super) struct Disk<'a> {
    root: &'a Path,
    dir: Dir,
    anchor: Metadata,
}

impl<'a> Disk<'a> {
    pub(super) fn open(root: &'a Path) -> io::Result<Self> {
        let dir = Dir::open_ambient_dir(root, ambient_authority())?;
        let anchor = dir.dir_metadata()?;
        Ok(Self { root, dir, anchor })
    }

    pub(super) fn still_current(&self) -> bool {
        Dir::open_ambient_dir(self.root, ambient_authority())
            .and_then(|dir| dir.dir_metadata())
            .is_ok_and(|meta| same_file(&meta, &self.anchor))
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    pub(super) fn manifest_path(&self, name: &str) -> PathBuf {
        self.path(&manifest_name(name))
    }

    pub(super) fn allowed_file(&self, path: &Path) -> Option<String> {
        if path.parent()? != self.root {
            return None;
        }
        let name = path.file_name()?.to_str()?;
        file_parts(name)?;
        Some(name.to_owned())
    }

    fn names(&self) -> io::Result<Vec<String>> {
        Ok(self
            .dir
            .entries()?
            .filter_map(Result::ok)
            .filter_map(|entry| entry.file_name().into_string().ok())
            .collect())
    }

    fn open_regular(&self, name: &str, max: u64) -> io::Result<(File, Metadata)> {
        let mut options = OpenOptions::new();
        options.read(true).follow(FollowSymlinks::No);
        let file = self.dir.open_with(name, &options)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.len() > max {
            return Err(io::Error::other("Invalid tool output file"));
        }
        Ok((file, meta))
    }

    fn read_at_most(&self, name: &str, max: u64) -> io::Result<Vec<u8>> {
        let (file, meta) = self.open_regular(name, max)?;
        if meta.nlink() != 1 {
            return Err(io::Error::other("Tool output may not have hard links"));
        }
        read_bounded(file, meta.len())
    }

    fn remove(&self, name: &str) -> bool {
        match self.dir.symlink_metadata(name) {
            Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
                self.dir.remove_file(name).is_ok()
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => true,
            _ => false,
        }
    }

    pub(super) fn delete_pair(&self, name: &str) -> bool {
        let manifest = self.remove(&manifest_name(name));
        let content = self.remove(name);
        manifest && content
    }

    fn staged(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create_new(true)
            .follow(FollowSymlinks::No);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = self.dir.open_with(name, &options)?;
        let result = file.write_all(bytes).and_then(|()| file.sync_all());
        if result.is_err() {
            drop(file);
            self.remove(name);
        }
        result
    }

    fn publish_new(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let stem = if name == KEY_FILE {
            KEY_FILE
        } else {
            ".tool-output"
        };
        let staging = format!("{stem}.{}.manifest.pending", Uuid::new_v4().simple());
        self.staged(&staging, bytes)?;
        let result = self.dir.hard_link(&staging, &self.dir, name);
        self.remove(&staging);
        result
    }

    fn replace_manifest(&self, name: &str, bytes: &[u8]) -> io::Result<()> {
        let staging = format!(".tool-output-{}.manifest.pending", Uuid::new_v4().simple());
        self.staged(&staging, bytes)?;
        let result = self.dir.rename(&staging, &self.dir, name);
        if result.is_err() {
            self.remove(&staging);
        }
        result
    }

    fn read_signing_key(&self, app: &AppHandle) -> io::Result<Option<hmac::Key>> {
        let (file, meta) = match self.open_regular(KEY_FILE, KEY_BYTES) {
            Ok(opened) => opened,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(io::Error::other(STORAGE_ERROR)),
        };
        let mut recover = None;
        if meta.nlink() == 2 {
            recover = self
                .names()?
                .into_iter()
                .filter(|name| {
                    name.starts_with(&format!("{KEY_FILE}.")) && name.ends_with(".pending")
                })
                .find(|name| {
                    self.open_regular(name, KEY_BYTES)
                        .is_ok_and(|(_, pending)| same_file(&meta, &pending))
                });
        }
        if meta.nlink() != 1 && recover.is_none() {
            return Err(io::Error::other(STORAGE_ERROR));
        }
        let blob = read_bounded(file, meta.len())?;
        let encoded = format!("{}{}", crate::credentials::PREFIX, STANDARD.encode(blob));
        let saved = crate::credentials::unprotect(app, &encoded)
            .ok_or_else(|| io::Error::other(STORAGE_ERROR))?;
        let key = Zeroizing::new(STANDARD.decode(saved).map_err(io::Error::other)?);
        if key.len() != 32 {
            return Err(io::Error::other(STORAGE_ERROR));
        }
        if let Some(recover) = recover {
            self.remove(&recover);
        }
        Ok(Some(hmac::Key::new(hmac::HMAC_SHA256, &key)))
    }

    pub(super) fn signing_key(&self, app: &AppHandle) -> io::Result<hmac::Key> {
        if let Some(key) = self.read_signing_key(app)? {
            return Ok(key);
        }
        let mut key = Zeroizing::new([0_u8; 32]);
        SystemRandom::new()
            .fill(key.as_mut())
            .map_err(|_| io::Error::other(STORAGE_ERROR))?;
        let encoded_key = Zeroizing::new(STANDARD.encode(key.as_ref()));
        let sealed = crate::credentials::protect(app, &encoded_key)
            .ok()
            .flatten()
            .ok_or_else(|| io::Error::other(STORAGE_ERROR))?;
        let blob = STANDARD
            .decode(
                sealed
                    .strip_prefix(crate::credentials::PREFIX)
                    .unwrap_or_default(),
            )
            .map_err(io::Error::other)?;
        match self.publish_new(KEY_FILE, &blob) {
            Ok(()) => Ok(hmac::Key::new(hmac::HMAC_SHA256, key.as_ref())),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => self
                .read_signing_key(app)?
                .ok_or_else(|| io::Error::other(STORAGE_ERROR)),
            Err(error) => Err(error),
        }
    }

    pub(super) fn read_entry(&self, name: &str, key: &hmac::Key) -> Option<Entry> {
        let parts = file_parts(name)?;
        let data = self
            .read_at_most(&manifest_name(name), MANIFEST_BYTES)
            .ok()?;
        let manifest: Manifest = serde_json::from_slice(&data).ok()?;
        if manifest.unsigned.content_file != name || manifest.unsigned.content_bytes > MAX_BYTES {
            return None;
        }
        let signature = parse_hash(&manifest.signature)?;
        let unsigned = serde_json::to_vec(&manifest.unsigned).ok()?;
        hmac::verify(key, &unsigned, &signature).ok()?;
        let record = Record::parse(&manifest.unsigned.record)?;
        if parts.0 != owner_hash(&record.chat)
            || parts.1 != owner_hash(record.terminal.as_deref().unwrap_or_default())
            || parts.2 != record.handle
            || manifest.unsigned.content_bytes != record.chars as u64 * 2
            || parse_hash(&manifest.unsigned.content_sha256).is_none()
        {
            return None;
        }
        Some(Entry { manifest, record })
    }

    pub(super) fn live_bytes(&self, entry: &Entry, now: u64) -> Option<Vec<u8>> {
        if entry.record.expired(now) {
            self.delete_pair(entry.content_file());
            return None;
        }
        self.verified_bytes(entry)
    }

    fn verified_bytes(&self, entry: &Entry) -> Option<Vec<u8>> {
        let unsigned = &entry.manifest.unsigned;
        let bytes = self
            .read_at_most(entry.content_file(), unsigned.content_bytes)
            .ok();
        if bytes.as_ref().is_none_or(|bytes| {
            bytes.len() as u64 != unsigned.content_bytes
                || hex(digest(&SHA256, bytes).as_ref()) != unsigned.content_sha256
        }) {
            self.delete_pair(entry.content_file());
            return None;
        }
        bytes
    }

    pub(super) fn write(
        &self,
        record: Record,
        value: Value,
        data: &[u8],
        key: &hmac::Key,
    ) -> io::Result<Entry> {
        let name = format!(
            "{}_{}{OWNERSHIP}{}-{}-{}.log",
            now_ms(),
            Uuid::new_v4().as_u128() as u32,
            owner_hash(&record.chat),
            owner_hash(record.terminal.as_deref().unwrap_or_default()),
            record.handle
        );
        let mut manifest = Manifest {
            unsigned: UnsignedManifest {
                record: value,
                content_file: name.clone(),
                content_bytes: data.len() as u64,
                content_sha256: hex(digest(&SHA256, data).as_ref()),
            },
            signature: String::new(),
        };
        let signed = manifest.sign(key)?;
        self.staged(&name, data)?;
        if let Err(error) = self.publish_new(&manifest_name(&name), &signed) {
            self.remove(&name);
            return Err(error);
        }
        Ok(Entry { manifest, record })
    }

    pub(super) fn touch(&self, entry: &mut Entry, key: &hmac::Key, now: u64) {
        let previous = entry.manifest.unsigned.record["accessedAt"].clone();
        entry.manifest.unsigned.record["accessedAt"] = json!(now);
        let result = entry
            .manifest
            .sign(key)
            .and_then(|data| self.replace_manifest(&manifest_name(entry.content_file()), &data));
        if result.is_ok() {
            entry.record.accessed_at = now as f64;
        } else {
            entry.manifest.unsigned.record["accessedAt"] = previous;
        }
    }

    pub(super) fn entries(&self, key: &hmac::Key) -> impl Iterator<Item = Entry> {
        self.names()
            .unwrap_or_default()
            .into_iter()
            .filter_map(|name| self.read_entry(name.strip_suffix(META_EXT)?, key))
    }

    pub(super) fn delete_owned(&self, chat: Option<&str>, terminal: Option<&str>) -> usize {
        let chat = chat.map(owner_hash);
        let terminal = terminal.map(owner_hash);
        self.names()
            .unwrap_or_default()
            .into_iter()
            .filter(|name| {
                file_parts(name).is_some_and(|(name_chat, name_terminal, _)| {
                    chat.as_deref().is_none_or(|chat| chat == name_chat)
                        && terminal
                            .as_deref()
                            .is_none_or(|terminal| terminal == name_terminal)
                        && self.delete_pair(name)
                })
            })
            .count()
    }

    pub(super) fn enforce_quota(&self, key: &hmac::Key) {
        let mut entries: Vec<_> = self.entries(key).collect();
        entries.sort_by(|left, right| right.record.accessed_at.total_cmp(&left.record.accessed_at));
        let mut sessions = HashMap::<String, (usize, usize)>::new();
        let mut total_count = 0;
        let mut total_chars = 0;
        for entry in entries {
            if self.verified_bytes(&entry).is_none() {
                continue;
            }
            let (count, chars) = sessions.entry(entry.record.chat.clone()).or_default();
            if total_count >= MAX_GLOBAL_COUNT
                || *count >= MAX_SESSION_COUNT
                || total_chars + entry.record.chars > MAX_GLOBAL_CHARS
                || *chars + entry.record.chars > MAX_SESSION_CHARS
            {
                self.delete_pair(entry.content_file());
                continue;
            }
            *count += 1;
            *chars += entry.record.chars;
            total_count += 1;
            total_chars += entry.record.chars;
        }
    }

    pub(super) fn cleanup(&self, key: Option<&hmac::Key>, now: u64) {
        let names = self.names().unwrap_or_default();
        let mut managed_content = HashSet::new();
        for name in &names {
            if name.strip_suffix(".manifest.pending").is_some_and(|file| {
                file.starts_with(".tool-output-")
                    || numbered_name(file).is_some_and(is_handle)
            }) {
                if self.old(name, ORPHAN_AGE) {
                    self.remove(name);
                }
                continue;
            }
            if name.starts_with(&format!("{KEY_FILE}.")) && name.ends_with(".pending") {
                if self.old(name, ORPHAN_AGE) {
                    self.remove(name);
                }
                continue;
            }
            let Some(content) = name
                .strip_suffix(META_EXT)
                .filter(|name| output_name(name).is_some())
            else {
                continue;
            };
            if let Some(key) = key {
                if let Some(entry) = self.read_entry(content, key) {
                    if self.live_bytes(&entry, now).is_some() {
                        managed_content.insert(content);
                    }
                } else if self.old(name, ORPHAN_AGE) {
                    self.remove(name);
                }
            } else if self.old(name, PERSISTED_AGE) {
                self.delete_pair(content);
            } else {
                managed_content.insert(content);
            }
        }
        for name in &names {
            if output_name(name).is_some()
                && !managed_content.contains(name.as_str())
                && self.old(name, ORPHAN_AGE)
            {
                self.remove(name);
            }
        }
        if let Some(key) = key {
            self.enforce_quota(key);
        }
    }

    fn old(&self, name: &str, age: Duration) -> bool {
        self.dir
            .symlink_metadata(name)
            .and_then(|meta| meta.modified())
            .is_ok_and(|time| {
                SystemTime::now()
                    .duration_since(time.into_std())
                    .unwrap_or_default()
                    >= age
            })
    }
}

impl Manifest {
    fn sign(&mut self, key: &hmac::Key) -> io::Result<Vec<u8>> {
        let unsigned = serde_json::to_vec(&self.unsigned)?;
        self.signature = hex(hmac::sign(key, &unsigned).as_ref());
        let data = serde_json::to_vec(&self)?;
        if data.len() > MANIFEST_BYTES as usize {
            return Err(io::Error::other(WRITE_LIMIT_ERROR));
        }
        Ok(data)
    }
}

fn read_bounded(file: File, length: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(length as usize);
    file.take(length + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != length {
        return Err(io::Error::other("Tool output changed while being read"));
    }
    Ok(bytes)
}

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.dev() == b.dev() && a.ino() == b.ino()
}

fn manifest_name(file: &str) -> String {
    format!("{file}{META_EXT}")
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(hex, "{byte:02x}");
    }
    hex
}

fn parse_hash(value: &str) -> Option<[u8; 32]> {
    if value.len() != 64 || !value.bytes().all(is_hex) {
        return None;
    }
    let mut bytes = [0; 32];
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&value[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(bytes)
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
}

fn owner_hash(value: &str) -> String {
    hex(&digest(&SHA256, value.as_bytes()).as_ref()[..12])
}

fn numbered_name(name: &str) -> Option<&str> {
    let mut pieces = name.splitn(3, '_');
    let (created, serial, tail) = (pieces.next()?, pieces.next()?, pieces.next()?);
    if created.is_empty()
        || serial.is_empty()
        || !created.bytes().all(|byte| byte.is_ascii_digit())
        || !serial.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(tail)
}

fn output_name(name: &str) -> Option<&str> {
    numbered_name(name.strip_suffix(".log")?)?.strip_prefix(&OWNERSHIP[1..])
}

fn file_parts(name: &str) -> Option<(&str, &str, &str)> {
    let rest = output_name(name)?;
    let mut pieces = rest.splitn(3, '-');
    let chat = pieces.next()?;
    let terminal = pieces.next()?;
    let handle = pieces.next()?;
    (chat.len() == 24
        && chat.bytes().all(is_hex)
        && terminal.len() == 24
        && terminal.bytes().all(is_hex)
        && is_handle(handle))
    .then_some((chat, terminal, handle))
}

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
