//! Per-session browser storage. WebView2 releases its files asynchronously
//! even after the caller has destroyed the native window.
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) struct TemporaryProfile(PathBuf);

impl TemporaryProfile {
    pub(crate) fn create(root: &Path, prefix: &str) -> Result<Self, String> {
        fs::create_dir_all(root).map_err(|e| e.to_string())?;
        tempfile::Builder::new()
            .prefix(prefix)
            .tempdir_in(root)
            .map(|dir| Self(dir.keep()))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TemporaryProfile {
    fn drop(&mut self) {
        retire(vec![std::mem::take(&mut self.0)]);
    }
}

fn retire(mut paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    tauri::async_runtime::spawn(async move {
        for delay in [150, 350, 800, 1500, 2500] {
            tokio::time::sleep(Duration::from_millis(delay)).await;
            for path in &paths {
                let _ = tokio::fs::remove_dir_all(path).await;
            }
            // A closing browser may recreate its profile after a successful removal.
            tokio::time::sleep(Duration::from_millis(250)).await;
            paths.retain(|path| path.try_exists().unwrap_or(true));
            if paths.is_empty() {
                break;
            }
        }
    });
}

#[cfg(windows)]
pub(crate) fn recover_plugin_cache(root: &Path) {
    retire(abandoned_profiles(root));
}

#[cfg(windows)]
fn abandoned_profiles(root: &Path) -> Vec<PathBuf> {
    use std::os::windows::fs::MetadataExt;
    let directory = |path: &Path| {
        // Reject both junctions and symbolic links.
        fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.file_attributes() & 0x400 == 0)
    };
    if !directory(root) {
        return vec![];
    }
    let Ok(entries) = fs::read_dir(root) else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name();
            let suffix = name.to_str()?.strip_prefix("browser-")?;
            let path = entry.path();
            if suffix.len() != 6
                || !suffix.bytes().all(|b| b.is_ascii_alphanumeric())
                || !directory(&path)
            {
                return None;
            }
            // Older builds left this exact WebView2 layout when exiting with files open.
            let mut contents = fs::read_dir(&path).ok()?;
            if let Some(child) = contents.next() {
                let child = child.ok()?;
                if child.file_name() != "EBWebView"
                    || !directory(&child.path())
                    || contents.next().is_some()
                {
                    return None;
                }
            }
            Some(path)
        })
        .collect()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    #[test]
    fn snapshot_excludes_unknown_directories_and_new_guests() {
        let root = tempfile::tempdir().unwrap();
        let old = root.path().join("browser-xY0123");
        fs::create_dir_all(old.join("EBWebView")).unwrap();
        fs::create_dir_all(root.path().join("browser-ABCDEF/user")).unwrap();
        fs::create_dir_all(root.path().join("browser-ABCDEF/EBWebView")).unwrap();
        fs::create_dir_all(root.path().join("browser-daily/EBWebView")).unwrap();
        let snapshot = abandoned_profiles(root.path());
        fs::create_dir(root.path().join("browser-000000")).unwrap();
        assert_eq!(snapshot, [old]);
    }
}
