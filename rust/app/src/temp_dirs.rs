use std::fs;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

use crate::dialogs::{Options, select_path};

const MANAGED_MARKER: &str = ".netcatty-managed-temp";
const SIGNING_KEY: &str = ".tool-output-signing-key";

pub(crate) struct TempDirs {
    default: PathBuf,
    preference_file: PathBuf,
    preference: Mutex<Preference>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Preference {
    custom_temp_dir: Option<PathBuf>,
}

impl TempDirs {
    pub(crate) fn load(default: PathBuf, preference_file: PathBuf) -> Self {
        let preference = fs::read(&preference_file)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Preference>(&bytes).ok())
            .filter(|pref| {
                pref.custom_temp_dir
                    .as_deref()
                    .is_none_or(|path| validate(path).is_ok())
            })
            .unwrap_or_default();
        Self {
            default,
            preference_file,
            preference: Mutex::new(preference),
        }
    }

    pub(crate) fn workspace(&self, kind: &str) -> io::Result<tempfile::TempDir> {
        let preference = self.preference.lock().unwrap();
        let dir = self.directory(&preference)?;
        tempfile::Builder::new()
            .prefix(&format!("{}{kind}-", workspace_prefix()))
            .tempdir_in(dir)
    }

    pub(crate) fn with_directory<T>(
        &self,
        action: impl FnOnce(&Path) -> io::Result<T>,
    ) -> io::Result<T> {
        let preference = self.preference.lock().unwrap();
        action(&self.directory(&preference)?)
    }

    pub(crate) fn contains_upload(&self, path: &Path) -> bool {
        let Some(parent) = path.parent() else {
            return false;
        };
        let Some(name) = parent.file_name().and_then(|name| name.to_str()) else {
            return false;
        };
        let Some((pid, suffix)) = name
            .strip_prefix("active-workspace-")
            .and_then(|name| name.split_once("-upload-"))
        else {
            return false;
        };
        if pid.parse::<u32>().is_err() || suffix.is_empty() {
            return false;
        }
        let preference = self.preference.lock().unwrap();
        self.directory(&preference)
            .is_ok_and(|root| parent.parent() == Some(root.as_path()))
            && fs::symlink_metadata(parent).is_ok_and(|meta| meta.is_dir() && !linked(&meta))
            && fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file() && !linked(&meta))
    }

    fn directory(&self, preference: &Preference) -> io::Result<PathBuf> {
        if let Some(directory) = &preference.custom_temp_dir {
            return validate(directory);
        }
        validate(&self.default)
    }

    fn set(&self, preference: &mut Preference, path: Option<PathBuf>) -> io::Result<PathBuf> {
        let next = Preference {
            custom_temp_dir: path.as_deref().map(validate).transpose()?,
        };
        let directory = self.directory(&next)?;
        let parent = self
            .preference_file
            .parent()
            .ok_or_else(|| io::Error::other("Temp directory preferences are unavailable."))?;
        fs::create_dir_all(parent)?;
        let mut staged = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut staged, &next)?;
        staged.flush()?;
        staged.as_file().sync_all()?;
        staged
            .persist(&self.preference_file)
            .map_err(|error| error.error)?;
        *preference = next;
        Ok(directory)
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum Request {
    Info,
    Choose,
    Set { directory: PathBuf },
    Reset,
    Clear,
    Path,
    Open,
}

#[tauri::command]
pub(crate) async fn temp_directory(
    window: WebviewWindow,
    request: Request,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if matches!(request, Request::Choose) {
        return select_path(window, Options::directory("Select Directory"))
            .await
            .map(|choice| json!(choice));
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = window.state::<TempDirs>();
        let mut preference = state.preference.lock().unwrap();
        window.state::<crate::app_lock::AppLock>().require_unlocked()?;
        Ok(match request {
            Request::Set { directory } => set_reply(state.set(&mut preference, Some(directory))),
            Request::Reset => set_reply(state.set(&mut preference, None)),
            request => {
                let directory = state.directory(&preference).map_err(|error| error.to_string())?;
                match request {
                    Request::Info => {
                        let (files, bytes) = usage(&directory);
                        json!({ "path": directory, "defaultPath": state.default, "isCustom": preference.custom_temp_dir.is_some(), "fileCount": files, "totalSize": bytes })
                    }
                    Request::Clear => match clear(&directory) {
                        Ok((deleted, failed)) => json!({ "deletedCount": deleted, "failedCount": failed }),
                        Err(error) => json!({ "deletedCount": 0, "failedCount": 0, "error": error.to_string() }),
                    },
                    Request::Path => json!(directory),
                    Request::Open => {
                        crate::open_file::open_default(&directory).map_err(|error| error.to_string())?;
                        json!({ "success": true })
                    }
                    _ => unreachable!("temp-directory mutations are handled before reading"),
                }
            }
        })
    }).await.map_err(|error| error.to_string())?
}

fn set_reply(result: io::Result<PathBuf>) -> Value {
    match result {
        Ok(directory) => json!({ "ok": true, "path": directory }),
        Err(error) => json!({ "ok": false, "error": error.to_string() }),
    }
}

fn workspace_prefix() -> String {
    format!("active-workspace-{}-", std::process::id())
}

fn validate(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || path
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(io::Error::other("Please enter an absolute directory path."));
    }
    let directory = if path.file_name().is_some_and(|name| name == "Netcatty") {
        path.to_path_buf()
    } else {
        path.join("Netcatty")
    };
    for ancestor in directory.ancestors() {
        match fs::symlink_metadata(ancestor) {
            Ok(metadata) if linked(&metadata) => {
                return Err(io::Error::other(
                    "Temporary directory must not traverse symbolic links.",
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    fs::create_dir_all(&directory)?;
    match fs::symlink_metadata(directory.join(MANAGED_MARKER)) {
        Ok(metadata) if metadata.is_file() && !linked(&metadata) => {}
        Err(error)
            if error.kind() == io::ErrorKind::NotFound
                && fs::read_dir(&directory)?.next().is_none() =>
        {
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(directory.join(MANAGED_MARKER))?;
        }
        _ => {
            return Err(io::Error::other(
                "Existing Netcatty directory is not empty and is not managed by Netcatty.",
            ));
        }
    }
    Ok(directory)
}

pub(crate) fn linked(metadata: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_REPARSE_POINT also identifies NTFS directory junctions.
        metadata.file_attributes() & 0x400 != 0
    }
    #[cfg(not(windows))]
    metadata.is_symlink()
}

fn usage(dir: &Path) -> (u64, u64) {
    let mut pending = vec![dir.to_path_buf()];
    let mut files = 0_u64;
    let mut bytes = 0_u64;
    while let Some(path) = pending.pop() {
        let Ok(entries) = fs::read_dir(&path) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry.file_name() == MANAGED_MARKER || entry.file_name() == SIGNING_KEY {
                continue;
            }
            let Ok(metadata) = fs::symlink_metadata(entry.path()) else {
                continue;
            };
            if metadata.is_dir() && !linked(&metadata) {
                pending.push(entry.path());
            } else {
                files += 1;
                bytes = bytes.saturating_add(metadata.len());
            }
        }
    }
    (files, bytes)
}

fn clear(dir: &Path) -> io::Result<(usize, usize)> {
    let prefix = workspace_prefix();
    let mut deleted = 0;
    let mut failed = 0;
    let secure_dir = cap_std::fs::Dir::open_ambient_dir(dir, cap_std::ambient_authority())?;
    for entry in secure_dir.entries()? {
        let entry = entry?;
        let name = entry.file_name();
        if name == MANAGED_MARKER
            || name == SIGNING_KEY
            || name.to_string_lossy().starts_with(&prefix)
        {
            continue;
        }
        let kind = entry.file_type()?;
        let result = if kind.is_dir() {
            secure_dir.remove_dir_all(&name)
        } else {
            secure_dir.remove_file(&name)
        };
        match result {
            Ok(()) => deleted += 1,
            Err(_) => failed += 1,
        }
    }
    Ok((deleted, failed))
}
