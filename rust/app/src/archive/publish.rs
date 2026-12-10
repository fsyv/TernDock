use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use super::{invalid, link_or_reparse};

struct Entry {
    relative: PathBuf,
    directory: bool,
}

enum Undo {
    NewDirectory(PathBuf),
    NewFile(PathBuf),
    PreviousFile { target: PathBuf, backup: PathBuf },
}

fn entries(root: &Path) -> io::Result<Vec<Entry>> {
    let mut artifacts = Vec::new();
    let mut pending = vec![PathBuf::new()];
    while let Some(relative) = pending.pop() {
        for child in fs::read_dir(root.join(relative))? {
            let child = child?;
            let path = child.path();
            let relative = path
                .strip_prefix(root)
                .map_err(io::Error::other)?
                .to_owned();
            let info = fs::symlink_metadata(path)?;
            let directory = info.is_dir() && !link_or_reparse(&info);
            if directory {
                pending.push(relative.clone());
            }
            artifacts.push(Entry {
                relative,
                directory,
            });
        }
    }
    artifacts.sort_by(|left, right| left.relative.cmp(&right.relative));
    Ok(artifacts)
}

fn inspect(target: &Path, directory: bool) -> io::Result<bool> {
    let info = match fs::symlink_metadata(target) {
        Ok(info) => info,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error),
    };
    let symbolic = link_or_reparse(&info);
    if directory && (!info.is_dir() || symbolic) {
        return Err(invalid(format!("Cannot extract into {}", target.display())));
    }
    if !directory && !info.is_file() && !symbolic {
        return Err(invalid(format!(
            "Cannot replace {} with a file",
            target.display()
        )));
    }
    Ok(true)
}

fn remove_file(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::fs::FileTypeExt;
        if fs::symlink_metadata(path)?.file_type().is_symlink_dir() {
            return fs::remove_dir(path);
        }
    }
    fs::remove_file(path)
}

fn rollback(changes: Vec<Undo>) -> io::Result<()> {
    let mut result = Ok(());
    for action in changes.into_iter().rev() {
        let restored = match action {
            Undo::NewDirectory(path) => fs::remove_dir(path),
            Undo::NewFile(path) => remove_file(&path),
            Undo::PreviousFile { target, backup } => fs::rename(backup, target),
        };
        if restored.is_err() {
            result = restored;
        }
    }
    result
}

pub(super) fn install_new(root: &Path, destination: &Path) -> io::Result<()> {
    let plan = entries(root)?;
    let mut changes = Vec::new();
    let result = (|| {
        for entry in plan {
            let target = destination.join(&entry.relative);
            if entry.directory {
                fs::create_dir(&target)?;
                changes.push(Undo::NewDirectory(target));
            } else {
                let source = root.join(entry.relative);
                #[cfg(unix)]
                if fs::symlink_metadata(&source)?.is_symlink() {
                    std::os::unix::fs::symlink(fs::read_link(&source)?, &target)?;
                } else {
                    fs::hard_link(&source, &target)?;
                }
                #[cfg(not(unix))]
                fs::hard_link(source, &target)?;
                changes.push(Undo::NewFile(target));
            }
        }
        Ok(())
    })();
    if let Err(error) = result {
        rollback(changes)?;
        return Err(error);
    }
    Ok(())
}

pub(super) fn install(
    stage: tempfile::TempDir,
    root: &Path,
    destination: &Path,
    source: &Path,
) -> io::Result<()> {
    let entries = entries(root)?;
    for entry in &entries {
        let target = destination.join(&entry.relative);
        if target.starts_with(stage.path()) || target == source {
            return Err(invalid(
                "An archive entry would overwrite its own source or staging directory",
            ));
        }
        if inspect(&target, entry.directory)?
            && fs::canonicalize(&target).is_ok_and(|path| path == source)
        {
            return Err(invalid("An archive entry would overwrite the archive"));
        }
    }

    let backup = stage.path().join("previous");
    fs::create_dir(&backup)?;
    let mut changes = Vec::new();
    let apply = (|| {
        for (index, entry) in entries.into_iter().enumerate() {
            let target = destination.join(&entry.relative);
            let exists = inspect(&target, entry.directory)?;
            if entry.directory {
                if !exists {
                    fs::create_dir(&target)?;
                    changes.push(Undo::NewDirectory(target));
                }
                continue;
            }
            if exists {
                let saved = backup.join(index.to_string());
                fs::rename(&target, &saved)?;
                changes.push(Undo::PreviousFile {
                    target: target.clone(),
                    backup: saved,
                });
            }
            fs::rename(root.join(entry.relative), &target)?;
            changes.push(Undo::NewFile(target));
        }
        Ok(())
    })();
    if let Err(error) = apply {
        if let Err(restore) = rollback(changes) {
            let recovery = stage.keep();
            return Err(io::Error::other(format!(
                "Extraction failed: {error}. Could not restore some entries: {restore}. Backup location: {}",
                recovery.display()
            )));
        }
        return Err(error);
    }
    Ok(())
}
