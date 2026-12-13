use serde::Serialize;
use std::env;
use std::path::{Path, PathBuf};

#[cfg(windows)]
pub(crate) mod windows;

pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return dirs::home_dir().unwrap_or_default().join(rest);
    }
    if path == "~" {
        return dirs::home_dir().unwrap_or_default();
    }
    PathBuf::from(path)
}

pub(crate) fn executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let bases = if path.components().count() > 1 {
        return is_executable(path).then(|| path.to_owned());
    } else {
        env::var_os("PATH").unwrap_or_default()
    };
    #[cfg(target_os = "macos")]
    let bases = crate::macos::shell_path(Some(&bases));
    env::split_paths(&bases).find_map(|base| {
        let path = base.join(name);
        if is_executable(&path) {
            return Some(path);
        }
        if cfg!(windows) && path.extension().is_none() {
            let path = path.with_extension("exe");
            return is_executable(&path).then_some(path);
        }
        None
    })
}

fn is_executable(path: &Path) -> bool {
    path.metadata().is_ok_and(|info| {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            info.is_file() && info.permissions().mode() & 0o111 != 0
        }
        #[cfg(not(unix))]
        {
            info.is_file()
        }
    })
}

#[tauri::command]
pub fn default_shell() -> String {
    #[cfg(windows)]
    {
        windows::pwsh().or_else(windows::powershell).map_or_else(
            || "powershell.exe".into(),
            |path| path.display().to_string(),
        )
    }
    #[cfg(target_os = "macos")]
    {
        // A Finder launch can omit SHELL. portable-pty falls back to the
        // current user's configured login shell in the account database.
        portable_pty::CommandBuilder::new_default_prog().get_shell()
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
    }
}

#[derive(Serialize)]
pub struct ShellInfo {
    id: String,
    name: String,
    command: String,
    args: Vec<String>,
    #[cfg(windows)]
    icon: &'static str,
    #[cfg(windows)]
    #[serde(rename = "isDefault", skip_serializing_if = "std::ops::Not::not")]
    is_default: bool,
}

#[cfg(windows)]
#[tauri::command]
pub async fn discover_shells() -> Vec<ShellInfo> {
    windows::discover(windows::discover_distros().await)
}

#[cfg(not(windows))]
#[tauri::command]
pub fn discover_shells() -> Vec<ShellInfo> {
    let candidates: &[(&str, &str, &str, &[&str])] = &[
        ("bash", "Bash", "/bin/bash", &["-l"]),
        ("zsh", "Zsh", "/bin/zsh", &["-l"]),
        ("fish", "Fish", "fish", &["-l"]),
        ("sh", "Shell", "/bin/sh", &["-l"]),
    ];
    candidates
        .iter()
        .filter_map(|&(id, name, command, args)| {
            executable(command).map(|path| ShellInfo {
                id: id.into(),
                name: name.into(),
                command: path.display().to_string(),
                args: args.iter().map(|arg| (*arg).into()).collect(),
            })
        })
        .collect()
}

pub fn resolve(shell: Option<String>, args: Option<Vec<String>>) -> (String, Vec<String>) {
    let shell = shell.filter(|shell| !shell.trim().is_empty());
    let discovered = shell.as_ref().and_then(|requested| {
        #[cfg(windows)]
        let available = windows::discover(if requested.starts_with("wsl-") {
            windows::known_distros()
        } else {
            Vec::new()
        });
        #[cfg(not(windows))]
        let available = discover_shells();
        available.into_iter().find(|shell| shell.id == *requested)
    });
    if let Some(discovered) = discovered {
        return (discovered.command, args.unwrap_or(discovered.args));
    }
    let shell = shell.unwrap_or_else(default_shell);
    let shell = shell.trim().trim_matches('"').to_owned();
    let args = args.unwrap_or_else(|| {
        let name = shell.rsplit(['/', '\\']).next().unwrap_or_default();
        match name.to_ascii_lowercase().as_str() {
            "pwsh" | "pwsh.exe" | "powershell" | "powershell.exe" => vec!["-NoLogo".into()],
            "zsh" | "bash" | "fish" if cfg!(unix) => vec!["-l".into()],
            _ => Vec::new(),
        }
    });
    (shell, args)
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct PathStatus {
    exists: bool,
    is_file: bool,
    is_directory: bool,
    is_executable: bool,
}

#[tauri::command]
pub fn validate_path(path: &str, kind: Option<&str>) -> PathStatus {
    if path.is_empty() {
        return PathStatus::default();
    }
    let mut candidate = expand_home(path);
    if !candidate.exists()
        && kind == Some("file")
        && let Some(found) = executable(path)
    {
        candidate = found;
    }
    match candidate.metadata() {
        Ok(info) => PathStatus {
            exists: true,
            is_file: info.is_file(),
            is_directory: info.is_dir(),
            is_executable: is_executable(&candidate),
        },
        Err(_) => PathStatus::default(),
    }
}
