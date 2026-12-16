use std::fs::{self, Metadata};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::ipc::Response;
use tauri::{Manager, WebviewWindow};

pub mod tree;

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    Home,
    Drives,
    KnownHosts,
    List {
        path: PathBuf,
    },
    Stat {
        path: PathBuf,
        follow: bool,
    },
    Realpath {
        path: PathBuf,
    },
    Mkdir {
        path: PathBuf,
    },
    CreateEmpty {
        path: PathBuf,
    },
    Rename {
        old_path: PathBuf,
        new_path: PathBuf,
    },
    Delete {
        path: PathBuf,
        expected_type: Option<String>,
    },
    Write {
        path: PathBuf,
        content: Vec<u8>,
    },
}

fn file_type(metadata: &Metadata) -> &'static str {
    if metadata.is_symlink() {
        "symlink"
    } else if metadata.is_dir() {
        "directory"
    } else {
        "file"
    }
}

fn metadata(path: &Path, metadata: &Metadata, kind: &str) -> Value {
    let last_modified = metadata
        .modified()
        .ok()
        .and_then(|mtime| mtime.duration_since(UNIX_EPOCH).ok())
        .map(|time| time.as_millis());
    let mut entry = json!({
        "name": path.file_name().unwrap_or_default().to_string_lossy(),
        "type": kind,
        "size": metadata.len(),
        "lastModified": last_modified,
    });
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        entry["dev"] = json!(metadata.dev());
        entry["ino"] = json!(metadata.ino());
        entry["owner"] = json!(metadata.uid().to_string());
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        entry["hidden"] = json!(metadata.file_attributes() & 0x02 != 0);
    }
    entry
}

fn list(path: &Path) -> std::io::Result<Value> {
    let mut entries = Vec::new();
    for entry in fs::read_dir(path)?.flatten() {
        let path = entry.path();
        let Ok(own) = fs::symlink_metadata(&path) else {
            continue;
        };
        let kind = file_type(&own);
        let target = own.is_symlink().then(|| fs::metadata(&path).ok()).flatten();
        let mut info = metadata(&path, target.as_ref().unwrap_or(&own), kind);
        info["linkTarget"] = json!(target.as_ref().map(file_type));
        entries.push(info);
    }
    Ok(Value::Array(entries))
}

fn read_known_hosts() -> Value {
    let system = if cfg!(windows) {
        let dir = std::env::var_os("PROGRAMDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(r"C:\ProgramData"));
        dir.join("ssh/known_hosts")
    } else {
        PathBuf::from("/etc/ssh/ssh_known_hosts")
    };
    let paths = dirs::home_dir()
        .map(|home| home.join(".ssh/known_hosts"))
        .into_iter()
        .chain(std::iter::once(system));
    let mut all = String::new();
    for path in paths {
        if let Ok(text) = fs::read_to_string(path)
            && !text.trim().is_empty()
        {
            all.push_str(&text);
            all.push('\n');
        }
    }
    if all.is_empty() {
        Value::Null
    } else {
        Value::String(all)
    }
}

fn operate(operation: Operation) -> std::io::Result<Value> {
    match operation {
        Operation::Home => Ok(json!(dirs::home_dir())),
        Operation::Drives => {
            let drives = if cfg!(windows) {
                ('A'..='Z')
                    .filter(|letter| PathBuf::from(format!("{letter}:\\")).exists())
                    .map(|letter| format!("{letter}:"))
                    .collect::<Vec<_>>()
            } else {
                Vec::new()
            };
            Ok(json!(drives))
        }
        Operation::KnownHosts => Ok(read_known_hosts()),
        Operation::List { path } => list(&path),
        Operation::Stat { path, follow } => {
            let result = if follow {
                fs::metadata(&path)
            } else {
                fs::symlink_metadata(&path)
            };
            let info = match result {
                Ok(info) => info,
                Err(error) if !follow && error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Value::Null);
                }
                Err(error) => return Err(error),
            };
            Ok(metadata(&path, &info, file_type(&info)))
        }
        Operation::Realpath { path } => {
            let absolute = fs::canonicalize(path)?;
            let text = absolute.to_string_lossy();
            if cfg!(windows) {
                if let Some(unc) = text.strip_prefix(r"\\?\UNC\") {
                    return Ok(json!(format!(r"\\{unc}")));
                }
                if let Some(standard) = text.strip_prefix(r"\\?\") {
                    return Ok(json!(standard));
                }
            }
            Ok(json!(text))
        }
        Operation::Mkdir { path } => {
            fs::create_dir_all(path)?;
            Ok(json!(true))
        }
        Operation::CreateEmpty { path } => {
            fs::File::create_new(path)?;
            Ok(json!(true))
        }
        Operation::Rename { old_path, new_path } => {
            fs::rename(old_path, new_path)?;
            Ok(json!(true))
        }
        Operation::Delete {
            path,
            expected_type,
        } => {
            let info = fs::symlink_metadata(&path)?;
            let actual = file_type(&info);
            if expected_type
                .as_deref()
                .is_some_and(|expected| expected != actual)
            {
                return Err(std::io::Error::other(format!(
                    "Local target changed before replace: found {actual}"
                )));
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::FileTypeExt;
                if info.file_type().is_symlink_dir() {
                    fs::remove_dir(path)?;
                    return Ok(json!(true));
                }
            }
            if info.is_dir() {
                let name = path
                    .file_name()
                    .ok_or_else(|| std::io::Error::other("Cannot remove a filesystem root"))?;
                let parent = path
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let target = fs::canonicalize(parent)?.join(name);
                if fs::canonicalize(&target)? != target {
                    return Err(std::io::Error::other(
                        "Local directory changed before removal",
                    ));
                }
                fs::remove_dir_all(target)?;
            } else {
                fs::remove_file(path)?;
            }
            Ok(json!(true))
        }
        Operation::Write { path, content } => {
            fs::write(path, content)?;
            Ok(json!(true))
        }
    }
}

#[tauri::command]
pub async fn operate_local_files(
    window: WebviewWindow,
    operation: Operation,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    tauri::async_runtime::spawn_blocking(move || {
        operate(operation).map_err(|error| error.to_string())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn read_local_file(
    window: WebviewWindow,
    path: PathBuf,
    max_bytes: Option<u64>,
) -> Result<Response, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    tauri::async_runtime::spawn_blocking(move || -> std::io::Result<Response> {
        let mut file = fs::File::open(path)?;
        let info = file.metadata()?;
        if !info.is_file() {
            return Err(std::io::Error::other(
                "The requested path is not a regular file",
            ));
        }
        let limit = max_bytes.filter(|max| *max > 0).unwrap_or(u64::MAX);
        if info.len() > limit {
            file.seek(SeekFrom::Start(info.len() - limit))?;
        }
        let mut bytes = Vec::new();
        file.take(limit).read_to_end(&mut bytes)?;
        Ok(Response::new(bytes))
    })
    .await
    .map_err(|error| error.to_string())?
    .map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn new_file_does_not_truncate_a_file_missing_from_the_listing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("新文件.txt");
        let create = || operate(Operation::CreateEmpty { path: path.clone() });
        create().unwrap();
        fs::write(&path, b"preserve").unwrap();
        assert_eq!(create().unwrap_err().kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&path).unwrap(), b"preserve");
    }
}
