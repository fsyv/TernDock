//! HTML drops have bytes but no trustworthy absolute paths. Stage one
//! confirmed selection per authenticated connection, scoped to its current
//! view. No path, filesystem handle or file contents are returned to JS.
use super::{INVALID, Packet, Value, json};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use std::{
    collections::HashSet,
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use uuid::Uuid;

const LIMIT: u64 = 256 * 1024 * 1024;
const CHUNK: usize = 192 * 1024;
const ERROR: &str = "无法准备拖入的文件，请检查名称、大小或改用文件选择器";
const BUSY: &str = "已有文件正在准备或发送，请完成后重试";

#[derive(Clone, Default)]
pub(crate) struct Drops(Arc<Mutex<Option<Stage>>>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    parts: Vec<String>,
    size: u64,
    #[serde(default)]
    directory: bool,
}

fn component(s: &str) -> bool {
    if s.trim().is_empty() || s.len() > 255 || s.ends_with(['.', ' '])
        || s.chars().any(|c| c.is_control() || matches!(c, '/' | '\\' | ':' | '?' | '"'
            | '<' | '>' | '|' | '*' | '\u{2028}'..='\u{202e}' | '\u{2066}'..='\u{2069}')) {
        return false;
    }
    let base = s.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
    !matches!(base.as_str(), "CON" | "NUL" | "PRN" | "AUX" | "CONIN$" | "CONOUT$")
        && !["COM", "LPT"].iter().any(|&prefix| base.strip_prefix(prefix).is_some_and(|n|
            matches!(n, "0"|"1"|"2"|"3"|"4"|"5"|"6"|"7"|"8"|"9"|"¹"|"²"|"³")))
}

fn plan(request: &Value) -> Result<(Vec<Entry>,u64), String> {
    let rows = request["entries"].as_array().filter(|a| (1..=256).contains(&a.len())).ok_or(ERROR)?;
    let mut seen = HashSet::new();
    let mut total = 0;
    let mut items = Vec::new();
    for raw in rows {
        let row: Entry = serde_json::from_value(raw.clone()).map_err(|_| ERROR)?;
        if !(1..=12).contains(&row.parts.len()) || !row.parts.iter().all(|s| component(s))
            || row.parts.join("/").len() > 960 || !seen.insert(row.parts.join("/").to_lowercase())
            || row.size > LIMIT - total || row.directory && row.size != 0 {
            return Err(ERROR.into());
        }
        total += row.size;
        items.push(row);
    }
    Ok((items,total))
}

struct Stage {
    id: Uuid,
    connection: Uuid,
    // Close open files before deleting their temporary directory on Windows.
    files: Vec<Option<(File,u64)>>,
    _dir: tempfile::TempDir,
    root: PathBuf,
    next: usize,
    offset: u64,
    submitted: Option<u64>,
    interrupted: Option<Instant>,
    touched: Instant,
}

fn directory(path: &Path) -> Result<(),String> {
    if let Err(e) = fs::create_dir(path)
        && e.kind() != std::io::ErrorKind::AlreadyExists { return Err(ERROR.into()); }
    let meta = fs::symlink_metadata(path).map_err(|_| ERROR)?;
    if !meta.is_dir() || meta.is_symlink() { return Err(ERROR.into()); }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 { return Err(ERROR.into()); }
    }
    Ok(())
}

impl Stage {
    fn begin(id: Uuid, connection: Uuid, items: Vec<Entry>) -> Result<Self,String> {
        let dir = tempfile::Builder::new().prefix("td-drop-").tempdir().map_err(|_| ERROR)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(dir.path(),fs::Permissions::from_mode(0o700)).map_err(|_| ERROR)?;
        }
        // A single transfer lease owns all paths. Multiple roots are grouped
        // into one folder so completing the first file cannot delete the next.
        let common = &items[0].parts[0];
        let one = items.iter().all(|e| &e.parts[0] == common);
        let root = if one { dir.path().join(common) } else { dir.path().join("TernDock") };
        if !one { directory(&root)?; }
        let mut files = Vec::with_capacity(items.len());
        for item in items {
            let mut path = if one { dir.path().to_path_buf() } else { root.clone() };
            for part in &item.parts[..item.parts.len()-1] {
                path.push(part);
                directory(&path)?;
            }
            path.push(item.parts.last().unwrap());
            files.push(if item.directory {
                directory(&path)?;
                None
            } else {
                let file = File::create_new(path).map_err(|_| ERROR)?;
                (item.size != 0).then_some((file,item.size))
            });
        }
        Ok(Self { id, connection, files, _dir:dir, root, next:0, offset:0,
            submitted:None, interrupted:None, touched:Instant::now() })
    }

    fn advance(&mut self) {
        while self.files.get(self.next).is_some_and(Option::is_none) { self.next += 1; }
    }

    fn append(&mut self, request:&Value) -> Result<(),String> {
        self.advance();
        if request["index"].as_u64() != Some(self.next as u64)
            || request["offset"].as_u64() != Some(self.offset) { return Err(INVALID.into()); }
        let (file,size) = self.files.get_mut(self.next).and_then(Option::as_mut).ok_or(INVALID)?;
        let data = request["data"].as_str().filter(|s| !s.is_empty() && s.len() <= CHUNK/3*4)
            .ok_or(ERROR)?;
        let bytes = STANDARD.decode(data).map_err(|_| ERROR)?;
        if bytes.is_empty() || bytes.len() as u64 > *size - self.offset { return Err(ERROR.into()); }
        file.write_all(&bytes).map_err(|_| ERROR)?;
        self.offset += bytes.len() as u64;
        if self.offset == *size {
            self.files[self.next] = None;
            self.offset = 0;
        }
        self.touched = Instant::now();
        Ok(())
    }
}

impl Drops {
    pub(crate) fn clear(&self) {
        self.0.lock().unwrap().take();
    }

    /// Keep only the bytes of an already offered file available for the
    /// adapter's two-minute authenticated resume. No paths are re-sent.
    pub(crate) fn interrupted(&self) {
        let mut slot = self.0.lock().unwrap();
        let Some(stage) = slot.as_mut().filter(|s| s.submitted.is_some_and(|n| n != 0))
            else { *slot = None; return };
        if stage.interrupted.is_some() { return }
        let at = Instant::now();
        stage.interrupted = Some(at);
        let weak = Arc::downgrade(&self.0);
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(Duration::from_secs(120)).await;
            if let Some(state) = weak.upgrade() {
                let mut slot = state.lock().unwrap();
                if slot.as_ref().is_some_and(|s| s.interrupted == Some(at)) {
                    *slot = None;
                }
            }
        });
    }

    pub(crate) fn record(&self, event: &Value) {
        if event["incoming"] != false { return; }
        let mut slot = self.0.lock().unwrap();
        let Some(stage) = slot.as_mut() else {return};
        let Some(id) = event["id"].as_u64() else {return};
        if stage.submitted == Some(0) {stage.submitted = Some(id)}
        if stage.submitted == Some(id) && matches!(event["state"].as_str(),Some("offered"|"sending")) {
            stage.interrupted = None;
        }
        if stage.submitted == Some(id)
            && matches!(event["state"].as_str(), Some("complete"|"cancelled")) {
            *slot = None;
        }
    }

    fn reap(&self, id: Uuid) {
        let weak = Arc::downgrade(&self.0);
        tauri::async_runtime::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(15)).await;
                let Some(state) = weak.upgrade() else {break};
                let mut slot = state.lock().unwrap();
                let Some(stage) = slot.as_ref().filter(|s| s.id == id) else {break};
                if stage.submitted.is_some_and(|n| n != 0) {break}
                if stage.touched.elapsed() >= Duration::from_secs(60) {
                    *slot = None;
                    break;
                }
            }
        });
    }

    /// Only reached after the regular transfer permission and owner checks.
    /// The caller verifies the context again before handing results to IPC.
    pub(crate) async fn select(&self, window:WebviewWindow, connection:Uuid,
        cmd:Value, raw:&Value, peer:&str) -> Result<Option<Value>,String> {
        let action = cmd["action"].as_str().ok_or(INVALID)?;
        if action.starts_with("send") || action=="dropBegin" {
            // Transfers::authorize refused new sends if the adapter reoffered
            // an interrupted file. Otherwise a new user selection supersedes it.
            let mut slot = self.0.lock().unwrap();
            if slot.as_ref().is_some_and(|s|s.interrupted.is_some()) { *slot = None; }
        }
        if !action.starts_with("drop") {
            if action.starts_with("send") && self.0.lock().unwrap().is_some() {
                return Err(BUSY.into());
            }
            return super::choose(window,cmd).await;
        }
        let id = raw["dropId"].as_str().and_then(|s|Uuid::parse_str(s).ok()).ok_or(INVALID)?;
        if raw.to_string().len() > 384*1024 {return Err(ERROR.into())}
        if !window.is_focused().unwrap_or(false) {return Err("请在当前窗口中拖入文件".into())}
        let raw = raw.clone();
        let action = action.to_string();
        let drops = self.clone();
        let peer = peer.to_owned();
        tauri::async_runtime::spawn_blocking(move || {
            if action == "dropBegin" {
                let (items,bytes) = plan(&raw)?;
                if drops.0.lock().unwrap().is_some() {return Err(BUSY.into());}
                let first = &items[0].parts[0];
                let roots = items.iter().filter(|item| item.parts.len() == 1).count();
                let selection = if roots > 1 { format!("「{first}」等 {roots} 项") } else { format!("「{first}」") };
                let size = if bytes >= 1024 * 1024 { format!("{:.1} MiB", bytes as f64 / 1048576.0) }
                    else if bytes >= 1024 { format!("{:.1} KiB", bytes as f64 / 1024.0) }
                    else { format!("{bytes} B") };
                if !window.dialog()
                    .message(format!("将{selection}发送到{peer}？\n共 {} 项，{size}。对方确认后开始传输。",items.len()))
                    .title("发送文件").parent(&window)
                    .buttons(MessageDialogButtons::OkCancelCustom("发送".into(),"取消".into()))
                    .blocking_show() {return Err("已取消发送".into());}
                window.state::<crate::app_lock::AppLock>().require_unlocked()?;
                let stage = Stage::begin(id,connection,items)?;
                let mut slot = drops.0.lock().unwrap();
                if slot.is_some() {return Err(BUSY.into());}
                *slot = Some(stage);
                drop(slot);
                drops.reap(id);
                return Ok(None);
            }
            let mut slot = drops.0.lock().unwrap();
            let stage = slot.as_mut().filter(|s| s.id==id && s.connection==connection && s.submitted.is_none())
                .ok_or(INVALID)?;
            match action.as_str() {
                "dropCancel" => *slot = None,
                "dropChunk" => {
                    if let Err(error) = stage.append(&raw) { *slot=None; return Err(error); }
                }
                "dropCommit" => {
                    stage.advance();
                    if stage.next != stage.files.len() {return Err(ERROR.into());}
                    let paths = serde_json::to_value([&stage.root]).map_err(|_|ERROR)?;
                    let command = json!({"type":"transfer","action":"send","paths":paths});
                    Packet::json(&command)?;
                    stage.submitted = Some(0);
                    stage.touched = Instant::now();
                    return Ok(Some(command));
                }
                _ => return Err(INVALID.into()),
            }
            Ok(None)
        }).await.map_err(|_| ERROR.to_owned())?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn drop_staging_rejects_devices_traversal_aliases_and_oversize() {
        for name in ["..", "a/b", "x\\b", "CON.txt", "NUL", "lpt¹", "foo..", "dir ", "a:b"] {
            assert!(!component(name));
        }
        let row = json!({"parts":["文件.txt"],"size":4});
        assert!(plan(&json!({"entries":[row,row]})).is_err());
        assert!(plan(&json!({"entries":[{"parts":["x"],"size":LIMIT+1}]})).is_err());
    }
}
