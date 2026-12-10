use std::collections::{HashMap, VecDeque};
use std::fs::{self, Metadata};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::UNIX_EPOCH;

use icu_collator::{Collator, options::CollatorOptions};
use icu_locale_core::Locale;
use serde::{Deserialize, Serialize};
use tauri::ipc::Channel;
use tauri::{Manager, WebviewWindow};

const BATCH_SIZE: usize = 64;
const PROGRESS_INTERVAL: usize = 32;

type ScanKey = (String, String);

#[derive(Default)]
pub struct LocalTreeScans(Mutex<HashMap<ScanKey, Arc<AtomicBool>>>);

impl LocalTreeScans {
    pub fn cancel_window(&self, label: &str) {
        for ((owner, _), cancel) in self.0.lock().unwrap().iter() {
            if label == owner {
                cancel.store(true, Ordering::Release);
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanRequest {
    path: PathBuf,
    scan_id: String,
    locale: String,
    limits: Option<Limits>,
    stream_entries: bool,
    report_progress: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Limits {
    max_directories: Option<usize>,
    max_entries: Option<usize>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    local_path: PathBuf,
    relative_path: String,
    #[serde(rename = "type")]
    kind: &'static str,
    size: u64,
    last_modified: u128,
}

impl Entry {
    fn new(local_path: PathBuf, relative_path: String, info: &Metadata) -> Self {
        Self {
            local_path,
            relative_path,
            kind: if info.is_dir() { "directory" } else { "file" },
            size: info.len(),
            last_modified: info
                .modified()
                .ok()
                .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |elapsed| elapsed.as_millis()),
        }
    }
}

#[derive(Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum ScanEvent {
    Started,
    Entries {
        batch: Vec<Entry>,
    },
    Progress {
        file_count: usize,
        directory_count: usize,
        entry_count: usize,
    },
    End,
}

#[derive(Default)]
struct ScanCounts {
    files: usize,
    directories: usize,
    inspected_entries: usize,
    encountered_directories: usize,
}

impl ScanCounts {
    fn progress(&self) -> ScanEvent {
        ScanEvent::Progress {
            file_count: self.files,
            directory_count: self.directories,
            entry_count: self.files + self.directories,
        }
    }
}

struct Directory {
    path: PathBuf,
    relative: String,
    ancestry: Arc<Ancestor>,
}

struct Ancestor {
    real_path: PathBuf,
    parent: Option<Arc<Ancestor>>,
}

impl Ancestor {
    fn contains(&self, path: &Path) -> bool {
        let mut current = Some(self);
        while let Some(ancestor) = current {
            if ancestor.real_path == path {
                return true;
            }
            current = ancestor.parent.as_deref();
        }
        false
    }
}

fn linked(info: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if info.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    info.is_symlink()
}

fn require_running(cancelled: &AtomicBool) -> Result<(), String> {
    if cancelled.load(Ordering::Acquire) {
        Err("Local directory traversal cancelled".into())
    } else {
        Ok(())
    }
}

fn directory_limit(max: usize) -> String {
    format!(
        "Local directory traversal directory limit exceeded ({max}). Select a smaller folder to upload."
    )
}

fn entry_limit(max: usize) -> String {
    format!(
        "Local directory traversal entry limit exceeded ({max}). Select a smaller folder to upload."
    )
}

fn scan(
    request: &ScanRequest,
    cancelled: &AtomicBool,
    mut emit: impl FnMut(ScanEvent) -> Result<(), String>,
) -> Result<Vec<Entry>, String> {
    let metadata = fs::metadata(&request.path).map_err(|error| error.to_string())?;
    if !metadata.is_dir() {
        return Err("Selected path is not a directory".into());
    }
    require_running(cancelled)?;
    let limits = request.limits.as_ref();
    let max_directories = limits
        .and_then(|value| value.max_directories)
        .unwrap_or(50_000);
    let max_entries = limits
        .and_then(|value| value.max_entries)
        .unwrap_or(200_000);
    if max_directories == 0 {
        return Err(directory_limit(max_directories));
    }
    let root_name = request
        .path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let preferences = request
        .locale
        .parse::<Locale>()
        .map(Into::into)
        .unwrap_or_default();
    let collator = Collator::try_new(preferences, CollatorOptions::default())
        .map_err(|error| error.to_string())?;
    let root = Entry::new(request.path.clone(), root_name.clone(), &metadata);
    let real_path = fs::canonicalize(&request.path).map_err(|error| error.to_string())?;
    let mut queue = VecDeque::from([Directory {
        path: request.path.clone(),
        relative: root_name,
        ancestry: Arc::new(Ancestor {
            real_path,
            parent: None,
        }),
    }]);
    let mut counts = ScanCounts {
        directories: 1,
        encountered_directories: 1,
        ..ScanCounts::default()
    };
    let mut rows = Vec::new();
    if request.stream_entries {
        emit(ScanEvent::Entries { batch: vec![root] })?;
    } else {
        rows.push(root);
    }
    if request.report_progress {
        emit(counts.progress())?;
    }
    let mut reported = 1;
    while let Some(directory) = queue.pop_front() {
        require_running(cancelled)?;
        let mut children = Vec::new();
        for child in fs::read_dir(&directory.path).map_err(|error| error.to_string())? {
            require_running(cancelled)?;
            if counts.inspected_entries >= max_entries {
                return Err(entry_limit(max_entries));
            }
            counts.inspected_entries += 1;
            if let Ok(child) = child {
                let name = child.file_name();
                children.push((name.to_string_lossy().into_owned(), name, child.path()));
            }
        }
        children.sort_by(|left, right| collator.compare(&left.0, &right.0));
        for (label, name, child) in children {
            require_running(cancelled)?;
            let Ok(own) = fs::symlink_metadata(&child) else {
                continue;
            };
            let is_link = linked(&own);
            let info = if is_link {
                fs::metadata(&child).unwrap_or(own)
            } else {
                own
            };
            let relative = format!("{}/{label}", directory.relative);
            if info.is_dir() {
                if counts.encountered_directories >= max_directories {
                    return Err(directory_limit(max_directories));
                }
                counts.encountered_directories += 1;
                let real_path = if is_link {
                    let Ok(resolved) = fs::canonicalize(&child) else {
                        continue;
                    };
                    if directory.ancestry.contains(&resolved) {
                        continue;
                    }
                    resolved
                } else {
                    directory.ancestry.real_path.join(&name)
                };
                counts.directories += 1;
                queue.push_back(Directory {
                    path: child.clone(),
                    relative: relative.clone(),
                    ancestry: Arc::new(Ancestor {
                        real_path,
                        parent: Some(directory.ancestry.clone()),
                    }),
                });
            } else {
                counts.files += 1;
            }
            rows.push(Entry::new(child, relative, &info));
            if request.stream_entries && rows.len() >= BATCH_SIZE {
                emit(ScanEvent::Entries {
                    batch: std::mem::take(&mut rows),
                })?;
            }
            let discovered = counts.directories + counts.files;
            if request.report_progress && discovered - reported >= PROGRESS_INTERVAL {
                emit(counts.progress())?;
                reported = discovered;
            }
        }
    }
    require_running(cancelled)?;
    if request.stream_entries && !rows.is_empty() {
        emit(ScanEvent::Entries {
            batch: std::mem::take(&mut rows),
        })?;
    }
    if request.report_progress {
        emit(counts.progress())?;
    }
    Ok(rows)
}

#[tauri::command]
pub async fn list_local_tree(
    window: WebviewWindow,
    request: ScanRequest,
    events: Channel<ScanEvent>,
) -> Result<Vec<Entry>, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if request.scan_id.is_empty() {
        return Err("Missing scan ID".into());
    }
    let key = (window.label().to_owned(), request.scan_id.clone());
    let cancelled = Arc::new(AtomicBool::new(false));
    {
        let state = window.state::<LocalTreeScans>();
        let mut scans = state.0.lock().unwrap();
        if scans.contains_key(&key) {
            return Err("Local directory traversal is already running".into());
        }
        scans.insert(key.clone(), cancelled.clone());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let emit = |event| events.send(event).map_err(|error| error.to_string());
        let result = emit(ScanEvent::Started).and_then(|()| scan(&request, &cancelled, emit));
        let _ = events.send(ScanEvent::End);
        window
            .state::<LocalTreeScans>()
            .0
            .lock()
            .unwrap()
            .remove(&key);
        result
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub fn cancel_local_tree_scan(window: WebviewWindow, scan_id: &str) {
    let state = window.state::<LocalTreeScans>();
    let key = (window.label().to_owned(), scan_id.to_owned());
    if let Some(cancelled) = state.0.lock().unwrap().get(&key) {
        cancelled.store(true, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn streams_nested_tree_with_empty_directories_and_enforces_the_visit_budget() {
        let base = tempfile::tempdir().unwrap();
        let path = base.path().join("fixture");
        fs::create_dir_all(path.join("中文/nested")).unwrap();
        fs::write(path.join("中文/size.txt"), "bytes").unwrap();
        let mut request = ScanRequest {
            path,
            scan_id: "fixture".into(),
            locale: "zh-CN".into(),
            limits: None,
            stream_entries: true,
            report_progress: true,
        };
        let mut names = Vec::new();
        let mut sizes = Vec::new();
        let mut progress = (0, 0);
        let cancelled = AtomicBool::new(false);
        let result = scan(&request, &cancelled, |event| {
            match event {
                ScanEvent::Entries { batch } => {
                    for row in batch {
                        names.push(row.relative_path);
                        if row.kind == "file" {
                            sizes.push(row.size);
                        }
                    }
                }
                ScanEvent::Progress {
                    file_count,
                    directory_count,
                    ..
                } => {
                    progress = (file_count, directory_count);
                }
                _ => {}
            }
            Ok(())
        })
        .unwrap();
        assert!(result.is_empty());
        assert_eq!(
            names,
            [
                "fixture",
                "fixture/中文",
                "fixture/中文/nested",
                "fixture/中文/size.txt"
            ]
        );
        assert_eq!(sizes, [5]);
        assert_eq!(progress, (1, 3));
        request.limits = Some(Limits {
            max_directories: None,
            max_entries: Some(1),
        });
        assert!(
            matches!(scan(&request, &cancelled, |_| Ok(())), Err(error) if error.contains("entry limit exceeded"))
        );
    }
}
