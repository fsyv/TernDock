//! Finder documents carry one opaque, profile-local ID. The saved host,
//! current grant and application are resolved by the usual launch path.
use super::{AppHandle, enqueue};
use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};
use url::Url;

const HEADER: &str = "TernDock Remote App 1\n";
const LENGTH: usize = HEADER.len() + 32 + 1;

// The packaging overlay registers distinct document types for the two apps.
// A raw development executable cannot handle Finder open-document events.
pub(crate) fn extension(app: &AppHandle) -> Option<&'static str> {
    match app.config().identifier.as_str() {
        "app.terndock.desktop" => Some("tdremote"),
        "app.terndock.qa" => Some("tdremoteqa"),
        _ => None,
    }
}

fn valid(key: &str) -> bool {
    key.len() == 32
        && key
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_key(file: &Path, ext: &str) -> Option<String> {
    if file.extension()?.to_str()? != ext {
        return None;
    }
    let meta = file.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != LENGTH as u64 {
        return None;
    }
    let handle = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(file)
        .ok()?;
    if !handle.metadata().ok()?.is_file() {
        return None;
    }
    let mut text = String::new();
    handle
        .take((LENGTH + 1) as u64)
        .read_to_string(&mut text)
        .ok()?;
    let key = text.strip_prefix(HEADER)?.strip_suffix('\n')?;
    valid(key).then(|| key.to_owned())
}

pub(crate) fn receive(app: &AppHandle, urls: &[Url]) {
    let Some(ext) = extension(app) else { return };
    let files: Vec<_> = urls
        .iter()
        .take(64)
        .filter(|u| {
            u.scheme() == "file"
                && u.host().is_none()
                && u.query().is_none()
                && u.fragment().is_none()
        })
        .filter_map(|u| u.to_file_path().ok())
        .filter(|p| p.extension().and_then(|s| s.to_str()) == Some(ext))
        .collect();
    if files.is_empty() {
        return;
    }
    let _ = crate::desktop_tray::reveal_main(app);
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        for path in files {
            if let Some(key) = read_key(&path, ext) {
                enqueue(&app, &key);
            }
        }
    });
}

pub(super) fn ensure(desktop: &Path, name: &str, key: &str, ext: &str) -> io::Result<bool> {
    if !valid(key) || name.contains('/') || !matches!(ext, "tdremote" | "tdremoteqa") {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // The host title is already filtered by filename_part. Bound UTF-8
    // bytes as well, leaving space for a collision suffix and extension.
    let mut name = name.to_owned();
    while name.len() > 220 {
        name.pop();
    }
    for i in 1..=100 {
        let leaf = if i == 1 {
            format!("{name}.{ext}")
        } else {
            format!("{name} ({i}).{ext}")
        };
        let path = desktop.join(leaf);
        match OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(format!("{HEADER}{key}\n").as_bytes())?;
                return Ok(true);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                if read_key(&path, ext).as_deref() == Some(key) {
                    return Ok(false);
                }
            }
            Err(err) => return Err(err),
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn macos_finder_shortcuts_bind_the_local_id_without_overwriting_documents() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let key = "9a".repeat(16);
        let other = "00".repeat(16);
        let original = root.join("编辑器.tdremoteqa");
        fs::write(&original, "keep").unwrap();
        assert!(ensure(root, "编辑器", &key, "tdremoteqa").unwrap());
        assert!(!ensure(root, "编辑器", &key, "tdremoteqa").unwrap());
        assert!(ensure(root, "编辑器", &other, "tdremoteqa").unwrap());
        assert_eq!(fs::read_to_string(original).unwrap(), "keep");
        let link = root.join("编辑器 (2).tdremoteqa");
        assert_eq!(read_key(&link, "tdremoteqa"), Some(key));
        assert!(read_key(&link, "tdremote").is_none());
        let alias = root.join("alias.tdremoteqa");
        symlink(&link, &alias).unwrap();
        assert!(read_key(&alias, "tdremoteqa").is_none());
        fs::write(&link, format!("{HEADER}{other}\nextra")).unwrap();
        assert!(read_key(&link, "tdremoteqa").is_none());
        assert!(ensure(root, "../bad", &other, "tdremote").is_err());
        assert!(ensure(root, "Editor", "not a launch ID", "tdremote").is_err());
        assert!(ensure(root, &"远".repeat(88), &other, "tdremote").unwrap());
    }
}
