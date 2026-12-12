//! Foundation Sunshine exposes host-side shares over paired, read-only WSS.
//! Local paths come exclusively from native dialogs, never from bridge input.
use super::{AppLock, Session, Streams, error, field, hosts};
use cap_fs_ext::DirExt;
use cap_std::fs::{Dir, OpenOptions};
use deskferry_sunshine::{FileMappingSession, RemoteFileEntry, RemoteFileKind, SharedFolder};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    fs,
    io::{self, Write},
    path::Path,
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

const MAX_DEPTH: usize = 64;
const MAX_ENTRIES: usize = 50_000;
const CANCELLED: &str = "下载已取消";
const EXISTS: &str = "本地已有同名文件或文件夹，请选择其他位置或名称";

struct Access {
    window: WebviewWindow,
    session: Arc<Session>,
    generation: u64,
}

impl Access {
    fn check(&self) -> Result<(), String> {
        let session = &self.session;
        session.app.state::<AppLock>().require_unlocked()?;
        let state = session.app.state::<Streams>();
        let sessions = state.sessions.lock().unwrap();
        let view = session.view.lock().unwrap();
        if !sessions
            .get(&session.id)
            .is_some_and(|s| Arc::ptr_eq(s, session))
            || view.stopped
            || !view.ready
            || view.generation != self.generation
            || self.window.label() != view.owner
        {
            return Err("请在已连接的串流窗口中访问共享文件夹".into());
        }
        Ok(())
    }

    fn connect(&self) -> Result<FileMappingSession, String> {
        self.check()?;
        let host = self.session.view.lock().unwrap().input.clone();
        let files = hosts::paired(&self.session.app, &host)?
            .open_file_mapping()
            .map_err(error)?;
        self.check()?;
        Ok(files)
    }

    fn list(&self, input: &Value) -> Result<Value, String> {
        let mut connection = self.connect()?;
        if input["mapping"].is_null() {
            let entries: Vec<_> = connection
                .mappings()
                .iter()
                .filter(|folder| allows(folder, "list"))
                .map(|folder| json!({"kind":"mapping", "id":folder.id, "name":folder.name}))
                .collect();
            return Ok(json!({"entries":entries}));
        }
        let mapping = field(input, "mapping")?;
        let path = input["path"].as_str().ok_or("共享路径无效")?;
        let share = get_share(&connection, mapping)?;
        let downloadable = allows(share, "read") && allows(share, "stat");
        let listing = connection.list(mapping, path).map_err(error)?;
        self.check()?;
        let entries: Vec<_> = listing
            .entries
            .iter()
            .map(|entry| {
                let kind = match entry.kind {
                    RemoteFileKind::Directory => "directory",
                    RemoteFileKind::File => "file",
                    RemoteFileKind::Other => "other",
                };
                json!({"kind":kind, "name":entry.name, "size":entry.size})
            })
            .collect();
        Ok(json!({"entries":entries, "truncated":listing.truncated, "downloadable":downloadable}))
    }
}

fn allows(share: &SharedFolder, operation: &str) -> bool {
    share.capabilities.iter().any(|cap| cap == operation)
}

fn get_share<'a>(files: &'a FileMappingSession, id: &str) -> Result<&'a SharedFolder, String> {
    files
        .mappings()
        .iter()
        .find(|share| share.id == id)
        .ok_or_else(|| "共享文件夹已移除，请刷新列表".into())
}

// Remote names are single Windows components, including when saving a whole
// mapping. Reject ambiguous device names, alternate data streams and spoofed
// extensions. Every new child is opened relative to its staging directory.
fn safe_name(entry: &RemoteFileEntry) -> Result<&str, String> {
    let name = entry.suggested_filename().filter(|name| {
        let stem = name.split('.').next().unwrap_or_default();
        stem == stem.trim_end()
            && name.encode_utf16().count() <= 255
            && !name.contains([
                '\u{202a}', '\u{202b}', '\u{202c}', '\u{202d}', '\u{202e}', '\u{2066}', '\u{2067}',
                '\u{2068}', '\u{2069}',
            ])
    });
    name.ok_or_else(|| "共享内容包含不安全或不支持的 Windows 文件名，已停止下载".into())
}

fn unused(path: &Path) -> Result<(), String> {
    match path.symlink_metadata() {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(error(err)),
        Ok(_) => Err(EXISTS.into()),
    }
}

fn stage_file(
    path: &Path,
    fill: impl FnOnce(&mut fs::File) -> Result<(), String>,
) -> Result<(), String> {
    unused(path)?;
    let parent = path.parent().ok_or("保存位置无效")?;
    let mut stage = tempfile::NamedTempFile::new_in(parent).map_err(error)?;
    fill(stage.as_file_mut())?;
    stage.persist_noclobber(path).map_err(error)?;
    Ok(())
}

fn stage_folder(
    parent: &Path,
    entry: &RemoteFileEntry,
    fill: impl FnOnce(&Dir) -> Result<(), String>,
) -> Result<(), String> {
    let destination = parent.join(safe_name(entry)?);
    unused(&destination)?;
    let stage = tempfile::Builder::new()
        .prefix(".terndock-")
        .tempdir_in(parent)
        .map_err(error)?;
    let parent = Dir::open_ambient_dir(parent, cap_std::ambient_authority()).map_err(error)?;
    let root = parent
        .open_dir_nofollow(stage.path().file_name().ok_or("保存位置无效")?)
        .map_err(error)?;
    fill(&root)?;
    drop(root);
    unused(&destination)?;
    // This module is Windows-only. Moving a directory cannot replace an
    // existing destination. Keep partial trees private until the final move.
    fs::rename(stage.path(), destination).map_err(error)?;
    let _ = stage.keep();
    Ok(())
}

struct Active {
    id: Uuid,
    cancelled: bool,
}

// One native destination picker / download per stream. Cancellation is
// scoped to the specific request, including while the picker is open.
static TRANSFERS: LazyLock<Mutex<HashMap<String, Active>>> = LazyLock::new(Mutex::default);
struct Transfer {
    access: Access,
    id: Uuid,
    files: usize,
    entries: usize,
    bytes: u64,
    reported: Instant,
}

impl Drop for Transfer {
    fn drop(&mut self) {
        TRANSFERS.lock().unwrap().remove(&self.access.session.id);
    }
}

impl Transfer {
    fn start(access: Access, id: Uuid) -> Result<Self, String> {
        let mut transfers = TRANSFERS.lock().unwrap();
        let key = &access.session.id;
        if transfers.contains_key(key) {
            return Err("当前会话已有下载正在进行".into());
        }
        transfers.insert(
            key.clone(),
            Active {
                id,
                cancelled: false,
            },
        );
        Ok(Self {
            access,
            id,
            files: 0,
            entries: 0,
            bytes: 0,
            reported: Instant::now(),
        })
    }

    fn cancelled(&self) -> bool {
        TRANSFERS
            .lock()
            .unwrap()
            .get(&self.access.session.id)
            .is_none_or(|t| t.cancelled)
    }

    fn check(&self) -> Result<(), String> {
        if self.cancelled() {
            return Err(CANCELLED.into());
        }
        self.access.check()
    }

    fn report(&mut self) {
        if self.reported.elapsed() >= Duration::from_millis(200) {
            self.reported = Instant::now();
            self.access.session.emit(json!({
                "type":"folderProgress","transferId":self.id.to_string(),
                "files":self.files,"bytes":self.bytes
            }));
        }
    }

    fn file(
        &mut self,
        connection: &mut FileMappingSession,
        mapping: &str,
        path: &str,
        output: &mut impl Write,
    ) -> Result<(), String> {
        self.check()?;
        let mut writer = ProgressWriter {
            transfer: self,
            output,
        };
        connection
            .download_to(mapping, path, &mut writer)
            .map_err(error)?;
        self.files += 1;
        self.report();
        self.check()
    }

    fn tree(
        &mut self,
        connection: &mut FileMappingSession,
        mapping: &str,
        path: &str,
        dir: &Dir,
        depth: usize,
    ) -> Result<(), String> {
        self.check()?;
        if depth > MAX_DEPTH {
            return Err("共享文件夹层级过深，请选择子文件夹下载".into());
        }
        let listing = connection.list(mapping, path).map_err(error)?;
        self.entries += listing.entries.len();
        if listing.truncated || self.entries > MAX_ENTRIES {
            return Err("文件夹列表不完整或文件过多，请分开下载".into());
        }
        for entry in listing.entries {
            self.check()?;
            let name = safe_name(&entry)?;
            let child = if path.is_empty() {
                name.to_owned()
            } else {
                format!("{path}/{name}")
            };
            match entry.kind {
                RemoteFileKind::Directory => {
                    dir.create_dir(name).map_err(error)?;
                    let next = dir.open_dir_nofollow(name).map_err(error)?;
                    self.tree(connection, mapping, &child, &next, depth + 1)?;
                }
                RemoteFileKind::File => {
                    let mut file = dir
                        .open_with(name, OpenOptions::new().create_new(true).write(true))
                        .map_err(error)?;
                    self.file(connection, mapping, &child, &mut file)?;
                }
                RemoteFileKind::Other => return Err("文件夹含有不支持的对象，已停止下载".into()),
            }
        }
        self.check()
    }

    fn download(&mut self, input: &Value) -> Result<Value, String> {
        self.check()?;
        let mapping = field(input, "mapping")?;
        let path = input["path"].as_str().ok_or("共享路径无效")?;
        let mut files = self.access.connect()?;
        let share = get_share(&files, mapping)?;
        if !allows(share, "read") || !allows(share, "stat") {
            return Err("此共享文件夹不允许下载".into());
        }
        let name = if path.is_empty() {
            share.name.clone()
        } else {
            path.rsplit('/').next().unwrap().to_owned()
        };
        let metadata = files.stat(mapping, path).map_err(error)?;
        drop(files); // A native picker can outlive a host's idle timeout.
        let entry = RemoteFileEntry {
            name,
            kind: metadata.kind,
            size: metadata.size,
        };
        let name = safe_name(&entry)?;
        self.check()?;
        let dialog = self
            .access
            .window
            .dialog()
            .file()
            .set_parent(&self.access.window);
        let selected = match entry.kind {
            RemoteFileKind::Directory => dialog
                .set_title(format!("选择保存「{name}」的本地文件夹"))
                .blocking_pick_folder(),
            RemoteFileKind::File => dialog
                .set_title("下载到本机")
                .set_file_name(name)
                .blocking_save_file(),
            RemoteFileKind::Other => return Err("仅支持下载普通文件和文件夹".into()),
        };
        let Some(selected) = selected else {
            return Ok(json!({"cancelled":true}));
        };
        self.check()?;
        let selected = selected.into_path().map_err(error)?;
        let mut files = self.access.connect()?;
        self.check()?;
        if entry.kind == RemoteFileKind::Directory {
            stage_folder(&selected, &entry, |root| {
                self.tree(&mut files, mapping, path, root, 0)
            })?;
        } else {
            stage_file(&selected, |file| self.file(&mut files, mapping, path, file))?;
        }
        Ok(json!({"files":self.files,"bytes":self.bytes}))
    }
}

struct ProgressWriter<'a, W> {
    transfer: &'a mut Transfer,
    output: &'a mut W,
}

impl<W: Write> Write for ProgressWriter<'_, W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.transfer.check().map_err(io::Error::other)?;
        let n = self.output.write(bytes)?;
        self.transfer.bytes += n as u64;
        self.transfer.report();
        Ok(n)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.output.flush()
    }
}

pub(super) async fn handle(
    window: WebviewWindow,
    session: Arc<Session>,
    action: String,
    input: Value,
) -> Result<Value, String> {
    let generation = session.view.lock().unwrap().generation;
    let access = Access {
        window,
        session,
        generation,
    };
    access.check()?;
    if action == "folderList" {
        return tauri::async_runtime::spawn_blocking(move || access.list(&input))
            .await
            .map_err(error)?;
    }
    let id = Uuid::parse_str(field(&input, "transferId")?).map_err(error)?;
    if action == "folderCancel" {
        if let Some(active) = TRANSFERS.lock().unwrap().get_mut(&access.session.id)
            && active.id == id
        {
            active.cancelled = true;
        }
        return Ok(Value::Null);
    }
    if action != "folderDownload" {
        return Err("未知的文件夹操作".into());
    }
    let mut transfer = Transfer::start(access, id)?;
    tauri::async_runtime::spawn_blocking(move || match transfer.download(&input) {
        Err(_) if transfer.cancelled() => Ok(json!({"cancelled":true})),
        result => result,
    })
    .await
    .map_err(error)?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> RemoteFileEntry {
        RemoteFileEntry {
            name: name.into(),
            kind: RemoteFileKind::Directory,
            size: None,
        }
    }

    #[test]
    fn rejects_unsafe_download_names() {
        for name in [
            "",
            ".",
            "..",
            "../escape",
            "a\\b",
            "C:/x",
            "\\\\server",
            "a:b",
            "sub.",
            "a ",
            "NUL",
            "com1.TXT",
            "CON .cfg",
            "test\u{202e}fdp.exe",
            &"x".repeat(256),
        ] {
            assert!(safe_name(&folder(name)).is_err(), "{name}");
        }
        for name in [".gitignore", "照片 2026", "hello.txt"] {
            assert_eq!(safe_name(&folder(name)).unwrap(), name);
        }
    }

    #[test]
    fn cancelled_and_colliding_saves_leave_no_partial_data() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file.txt");
        assert!(
            stage_file(&path, |file| {
                file.write_all(b"partial").unwrap();
                Err(CANCELLED.into())
            })
            .is_err()
        );
        assert!(
            stage_folder(root.path(), &folder("tree"), |dir| {
                dir.write("partial", b"test").unwrap();
                Err(CANCELLED.into())
            })
            .is_err()
        );
        assert_eq!(fs::read_dir(root.path()).unwrap().count(), 0);
        stage_file(&path, |f| f.write_all(b"first").map_err(error)).unwrap();
        assert!(stage_file(&path, |_| panic!("overwrote file")).is_err());
        assert_eq!(fs::read(path).unwrap(), b"first");
        stage_folder(root.path(), &folder("tree"), |dir| {
            dir.create_dir("nested").unwrap();
            dir.write("nested/file.txt", b"ok").map_err(error)
        })
        .unwrap();
        assert!(
            stage_folder(root.path(), &folder("tree"), |_| panic!(
                "overwrote directory"
            ))
            .is_err()
        );
        assert_eq!(
            fs::read(root.path().join("tree/nested/file.txt")).unwrap(),
            b"ok"
        );
    }
}
