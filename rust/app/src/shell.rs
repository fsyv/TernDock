use serde::Serialize;
use std::env;
use std::path::{Path, PathBuf};

pub fn expand_home(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return dirs::home_dir().unwrap_or_default().join(rest);
    }
    if path == "~" {
        return dirs::home_dir().unwrap_or_default();
    }
    PathBuf::from(path)
}

fn executable(name: &str) -> Option<PathBuf> {
    let path = Path::new(name);
    let bases = if path.components().count() > 1 {
        return is_executable(path).then(|| path.to_owned());
    } else {
        env::var_os("PATH").unwrap_or_default()
    };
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
    if cfg!(windows) {
        executable("pwsh.exe")
            .or_else(|| {
                env::var_os("ProgramFiles")
                    .map(PathBuf::from)
                    .map(|dir| dir.join("PowerShell/7/pwsh.exe"))
                    .filter(|path| path.is_file())
            })
            .map_or_else(
                || "powershell.exe".into(),
                |path| path.display().to_string(),
            )
    } else {
        env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into())
    }
}

#[derive(Serialize)]
pub struct ShellInfo {
    id: &'static str,
    name: &'static str,
    command: String,
    args: Vec<String>,
}

#[tauri::command]
pub fn discover_shells() -> Vec<ShellInfo> {
    let candidates: &[(&str, &str, &str, &[&str])] = if cfg!(windows) {
        &[
            ("pwsh", "PowerShell 7", "pwsh.exe", &["-NoLogo"]),
            (
                "powershell",
                "Windows PowerShell",
                "powershell.exe",
                &["-NoLogo"],
            ),
            ("cmd", "Command Prompt", "cmd.exe", &[]),
            ("wsl", "WSL", "wsl.exe", &[]),
        ]
    } else {
        &[
            ("bash", "Bash", "/bin/bash", &["-l"]),
            ("zsh", "Zsh", "/bin/zsh", &["-l"]),
            ("fish", "Fish", "fish", &["-l"]),
            ("sh", "Shell", "/bin/sh", &["-l"]),
        ]
    };
    candidates
        .iter()
        .filter_map(|&(id, name, command, args)| {
            executable(command).map(|path| ShellInfo {
                id,
                name,
                command: path.display().to_string(),
                args: args.iter().map(|arg| (*arg).into()).collect(),
            })
        })
        .collect()
}

pub fn resolve(shell: Option<String>, args: Option<Vec<String>>) -> (String, Vec<String>) {
    let shell = shell.filter(|shell| !shell.trim().is_empty());
    let discovered = shell.as_ref().and_then(|requested| {
        discover_shells()
            .into_iter()
            .find(|shell| shell.id == requested)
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
