use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::Mutex;
use std::time::Duration;

use tokio::io::AsyncReadExt;
use winreg::{
    RegKey,
    enums::{HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE},
};

use super::{ShellInfo, executable};

static DISCOVERED_DISTROS: Mutex<Option<Vec<String>>> = Mutex::new(None);

pub(super) fn cmd() -> PathBuf {
    env::var_os("ComSpec")
        .map(PathBuf::from)
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("cmd.exe"))
}

pub(super) fn powershell() -> Option<PathBuf> {
    executable("powershell.exe")
        .or_else(|| existing(system32().join("WindowsPowerShell/v1.0/powershell.exe")))
}

pub(super) fn pwsh() -> Option<PathBuf> {
    executable("pwsh.exe")
        .or_else(|| {
            registry_path(
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\pwsh.exe",
                "",
            )
            .and_then(existing)
        })
        .or_else(|| existing(program_files(false).join("PowerShell/7/pwsh.exe")))
}

pub(crate) fn git_bash() -> Option<PathBuf> {
    registry_path(r"SOFTWARE\GitForWindows", "InstallPath")
        .and_then(|path| existing(path.join("bin/bash.exe")))
        .or_else(|| existing(program_files(false).join("Git/bin/bash.exe")))
        .or_else(|| existing(program_files(true).join("Git/bin/bash.exe")))
}

pub(crate) fn cygwin() -> Option<PathBuf> {
    registry_path(r"SOFTWARE\Cygwin\setup", "rootdir")
        .or_else(|| registry_path(r"SOFTWARE\WOW6432Node\Cygwin\setup", "rootdir"))
        .and_then(|path| existing(path.join("bin/bash.exe")))
        .or_else(|| existing(PathBuf::from(r"C:\cygwin64\bin\bash.exe")))
}

pub(crate) fn wsl() -> Option<PathBuf> {
    existing(system32().join("wsl.exe"))
}

fn existing(path: PathBuf) -> Option<PathBuf> {
    path.is_file().then_some(path)
}

fn system32() -> PathBuf {
    env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
        .join("System32")
}

fn program_files(x86: bool) -> PathBuf {
    let (key, default) = if x86 {
        ("ProgramFiles(x86)", r"C:\Program Files (x86)")
    } else {
        ("ProgramFiles", r"C:\Program Files")
    };
    env::var_os(key)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(default))
}

fn registry_path(key: &str, name: &str) -> Option<PathBuf> {
    let root = RegKey::predef(HKEY_LOCAL_MACHINE);
    let key = root.open_subkey(key).ok()?;
    let path: String = key.get_value(name).ok()?;
    (!path.is_empty()).then(|| PathBuf::from(path))
}

pub(super) fn discover(distros: Vec<String>) -> Vec<ShellInfo> {
    let mut list = vec![info("cmd", "CMD", "cmd", cmd(), &[])];
    if let Some(path) = powershell() {
        list.push(info(
            "powershell",
            "Windows PowerShell",
            "powershell",
            path,
            &["-NoLogo"],
        ));
    }
    if let Some(path) = pwsh() {
        list.push(info("pwsh", "PowerShell 7", "pwsh", path, &["-NoLogo"]));
    }
    if let Some(path) = wsl() {
        list.extend(distros.into_iter().map(|name| {
            info(
                &distro_id(&name),
                &format!("{name} (WSL)"),
                distro_icon(&name),
                path.clone(),
                &["-d", &name],
            )
        }));
    }
    if let Some(path) = git_bash() {
        list.push(info(
            "git-bash",
            "Git Bash",
            "git-bash",
            path,
            &["--login", "-i"],
        ));
    }
    if let Some(path) = cygwin() {
        list.push(info("cygwin", "Cygwin", "cygwin", path, &["--login", "-i"]));
    }
    if let Some(index) = ["pwsh", "powershell", "cmd"]
        .iter()
        .find_map(|id| list.iter().position(|shell| shell.id == *id))
    {
        list[index].is_default = true;
    }
    list
}

fn info(id: &str, name: &str, icon: &'static str, command: PathBuf, args: &[&str]) -> ShellInfo {
    ShellInfo {
        id: id.into(),
        name: name.into(),
        icon,
        command: command.display().to_string(),
        args: args.iter().map(|arg| (*arg).into()).collect(),
        is_default: false,
    }
}

fn distro_id(name: &str) -> String {
    let mut id = String::from("wsl-");
    id.extend(name.to_lowercase().encode_utf16().map(|ch| match ch {
        45 | 48..=57 | 97..=122 => char::from(ch as u8),
        _ => '-',
    }));
    id
}

fn distro_icon(name: &str) -> &'static str {
    let name = name.to_lowercase();
    [
        ("ubuntu", "ubuntu"),
        ("debian", "debian"),
        ("kali", "kali"),
        ("alpine", "alpine"),
        ("suse", "opensuse"),
        ("fedora", "fedora"),
        ("arch", "arch"),
        ("oracle", "oracle"),
    ]
    .into_iter()
    .find_map(|(term, icon)| name.contains(term).then_some(icon))
    .unwrap_or("linux")
}

pub(crate) fn matches_shell_path(shell: &str, known: &Path) -> bool {
    let normalize = |value: &str| value.trim().replace('\\', "/").to_lowercase();
    known
        .to_str()
        .is_some_and(|known| normalize(shell) == normalize(known))
}

pub(crate) fn known_distros() -> Vec<String> {
    DISCOVERED_DISTROS
        .lock()
        .unwrap()
        .clone()
        .unwrap_or_else(registry_distros)
}

pub(crate) fn launch_args(shell: &str, mut args: Vec<String>, explicit_cwd: bool) -> Vec<String> {
    if explicit_cwd
        || !Path::new(shell)
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("wsl.exe") || name.eq_ignore_ascii_case("wsl")
            })
    {
        return args;
    }
    let mut index = 0;
    while let Some(arg) = args.get(index).map(String::as_str) {
        if matches!(arg, "--" | "--exec" | "-e") || !arg.starts_with('-') {
            break;
        }
        if arg == "--cd" || arg.starts_with("--cd=") {
            return args;
        }
        index += if matches!(
            arg,
            "--distribution" | "-d" | "--distribution-id" | "--user" | "-u" | "--shell-type"
        ) {
            2
        } else {
            1
        };
    }
    let index = index.min(args.len());
    args.splice(index..index, ["--cd".into(), "~".into()]);
    args
}

fn registry_distros() -> Vec<String> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    let Ok(key) = root.open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Lxss") else {
        return Vec::new();
    };
    key.enum_keys()
        .filter_map(|name| {
            let distro = key.open_subkey(name.ok()?).ok()?;
            let name: String = distro.get_value("DistributionName").ok()?;
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

pub(super) async fn discover_distros() -> Vec<String> {
    let Some(exe) = wsl() else { return Vec::new() };
    let mut command = tokio::process::Command::new(exe);
    command.args(["-l", "-q"]);
    let discovered = run(command, 64 * 1024, Duration::from_secs(5))
        .await
        .ok()
        .filter(|(status, _)| status.success())
        .map(|(_, bytes)| distro_lines(&bytes))
        .filter(|names| !names.is_empty())
        .unwrap_or_else(registry_distros);
    *DISCOVERED_DISTROS.lock().unwrap() = Some(discovered.clone());
    discovered
}

fn distro_lines(bytes: &[u8]) -> Vec<String> {
    let output = if bytes.contains(&0) {
        String::from_utf16_lossy(
            &bytes
                .as_chunks::<2>()
                .0
                .iter()
                .copied()
                .map(u16::from_le_bytes)
                .collect::<Vec<_>>(),
        )
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    output
        .lines()
        .filter_map(|line| {
            let line = line.replace('\0', "");
            let line = line.trim_matches(|ch: char| ch.is_whitespace() || ch == '\u{feff}');
            (!line.is_empty()).then(|| line.into())
        })
        .collect()
}

pub(crate) async fn run(
    mut command: tokio::process::Command,
    max_bytes: usize,
    timeout: Duration,
) -> io::Result<(ExitStatus, Vec<u8>)> {
    let mut child = command
        .creation_flags(0x08000000)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Shell probe output unavailable"))?
        .take((max_bytes + 1) as u64);
    let mut bytes = Vec::new();
    let (status, _) = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), stdout.read_to_end(&mut bytes))
    })
    .await??;
    if bytes.len() > max_bytes {
        return Err(io::Error::other("Shell probe output exceeds limit"));
    }
    Ok((status, bytes))
}
