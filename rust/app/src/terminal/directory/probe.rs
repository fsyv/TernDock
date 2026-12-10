use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use base64::Engine as _;
use netcatty_windows_webview::processes::Process;
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::shell::windows;

use super::{BASE64, below_path_limit, nonce};

const WSL_MARKER: &str = "NETCATTY_WSL_DIRECTORY_SESSION";
const WSL_SCRIPT: &str =
    include_str!("../../../../../electron/bridges/shellIntegration/directory-wsl.py");
const CYGWIN_SCRIPT: &str =
    include_str!("../../../../../electron/bridges/shellIntegration/directory-cygwin.sh");
const INTERACTIVE_BASH_ARGS: &[&str] = &["--login", "-l", "-i", "--noprofile", "--norc"];

pub(super) enum Probe {
    Wsl {
        executable: PathBuf,
        target: Vec<String>,
        nonce: String,
    },
    GitBash {
        bin: PathBuf,
    },
    Cygwin {
        executable: PathBuf,
        ps: PathBuf,
    },
}

#[derive(Default, Deserialize)]
pub(super) struct Reply {
    pub error: Option<String>,
    pub identity: Option<String>,
    pub cwd: Option<String>,
    pub home: Option<String>,
    pub files: Option<Value>,
    pub path: Option<String>,
}

impl Probe {
    pub(super) fn prepare(
        shell: &str,
        args: &[String],
        env: &HashMap<String, String>,
    ) -> Option<(Self, HashMap<String, String>)> {
        let path = Path::new(shell);
        let name = path.file_name()?.to_str()?;
        if name.eq_ignore_ascii_case("wsl.exe")
            && let Some(executable) = windows::wsl()
            && windows::matches_shell_path(shell, &executable)
            && let Some(target) = wsl_target(args)
        {
            let nonce = nonce::<24>()?;
            let forwarded = env
                .iter()
                .find(|(key, _)| key.eq_ignore_ascii_case("WSLENV"))
                .map(|(key, value)| (key.clone(), value.clone()))
                .or_else(|| {
                    std::env::var("WSLENV")
                        .ok()
                        .map(|value| ("WSLENV".into(), value))
                });
            let (key, forwarded) = forwarded.unwrap_or_else(|| ("WSLENV".into(), String::new()));
            let mut entries = forwarded
                .split(':')
                .filter(|entry| !entry.is_empty() && entry.split('/').next() != Some(WSL_MARKER))
                .collect::<Vec<_>>();
            let marker = format!("{WSL_MARKER}/u");
            entries.push(&marker);
            let overrides =
                HashMap::from([(key, entries.join(":")), (WSL_MARKER.into(), nonce.clone())]);
            return Some((
                Self::Wsl {
                    executable,
                    target,
                    nonce,
                },
                overrides,
            ));
        }
        if !name.eq_ignore_ascii_case("bash.exe")
            || !args
                .iter()
                .all(|arg| INTERACTIVE_BASH_ARGS.contains(&arg.as_str()))
        {
            return None;
        }
        if let Some(executable) = windows::git_bash()
            && windows::matches_shell_path(shell, &executable)
        {
            let bin = executable.parent()?.parent()?.join("usr/bin");
            if ["ps.exe", "readlink.exe", "cygpath.exe"]
                .iter()
                .all(|name| bin.join(name).is_file())
            {
                return Some((Self::GitBash { bin }, HashMap::new()));
            }
        }
        if let Some(executable) = windows::cygwin()
            && windows::matches_shell_path(shell, &executable)
        {
            let bin = executable.parent()?;
            let ps = bin.join("ps.exe");
            if ps.is_file() && bin.join("cygwin1.dll").is_file() {
                return Some((Self::Cygwin { executable, ps }, HashMap::new()));
            }
        }
        None
    }

    pub(super) fn shell_kind(&self) -> &'static str {
        match self {
            Self::Wsl { .. } => "wsl",
            Self::GitBash { .. } => "git-bash",
            Self::Cygwin { .. } => "cygwin",
        }
    }

    pub(super) fn posix(&self) -> bool {
        !matches!(self, Self::GitBash { .. })
    }

    pub(super) fn validate_posix(&self, path: &str) -> bool {
        path.starts_with('/')
            && below_path_limit(path)
            && (!matches!(self, Self::Cygwin { .. }) || !path.starts_with("//"))
    }

    pub(super) async fn query(
        &self,
        process: Process,
        env: &HashMap<String, String>,
        operation: &str,
        identity: &str,
        path: &str,
    ) -> Result<Reply, &'static str> {
        if !process.is_current() {
            return Err("unavailable");
        }
        let result = match self {
            Self::Wsl {
                executable,
                target,
                nonce,
            } => {
                let mut command = command(executable, env);
                let encoded = BASE64.encode(path.as_bytes());
                command.args(target).args([
                    "--cd",
                    "/",
                    "--exec",
                    "/usr/bin/python3",
                    "-I",
                    "-c",
                    WSL_SCRIPT,
                    operation,
                    nonce,
                    identity,
                    &encoded,
                ]);
                let (status, bytes) =
                    windows::run(command, 512 * 1024, Duration::from_millis(2500))
                        .await
                        .map_err(|_| "readFailed")?;
                if !status.success() {
                    return Err("readFailed");
                }
                serde_json::from_slice(&bytes).map_err(|_| "readFailed")?
            }
            Self::Cygwin { executable, ps } => {
                cygwin(executable, ps, env, process.pid, operation, path).await?
            }
            Self::GitBash { bin } => Reply {
                cwd: Some(
                    git_bash(bin, env, process)
                        .await
                        .ok_or("Git Bash directory integration is not ready")?,
                ),
                ..Default::default()
            },
        };
        if process.is_current() {
            Ok(result)
        } else {
            Err("unavailable")
        }
    }
}

fn wsl_target(args: &[String]) -> Option<Vec<String>> {
    static USER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i-u:\A[a-z_][a-z0-9_.-]*\$?\z)").expect("valid WSL user pattern")
    });
    let [option, distro, options @ ..] = args else {
        return None;
    };
    if !matches!(option.as_str(), "-d" | "--distribution")
        || !windows::known_distros().contains(distro)
    {
        return None;
    }
    let mut target = vec!["--distribution".into(), distro.clone()];
    for pair in options.chunks(2) {
        let [option, value] = pair else { return None };
        match option.as_str() {
            "--cd" if !value.is_empty() && !value.starts_with('-') => {}
            "-u" | "--user" if target.len() == 2 && USER.is_match(value) => {
                target.extend(["--user".into(), value.clone()])
            }
            _ => return None,
        }
    }
    Some(target)
}

fn command(executable: &Path, env: &HashMap<String, String>) -> Command {
    let mut command = Command::new(executable);
    command.envs(env);
    command
}

async fn git_command(
    bin: &Path,
    env: &HashMap<String, String>,
    executable: &str,
    args: &[&str],
) -> Option<String> {
    let mut command = command(&bin.join(executable), env);
    command.args(args);
    let (status, bytes) = windows::run(command, 128 * 1024, Duration::from_secs(2))
        .await
        .ok()?;
    status
        .success()
        .then(|| String::from_utf8_lossy(&bytes).into_owned())
}

async fn idle_git_bash(process: Process) -> Option<u32> {
    let check = tauri::async_runtime::spawn_blocking(move || process.idle_shell("bash.exe", true));
    tokio::time::timeout(Duration::from_millis(3200), check)
        .await
        .ok()?
        .ok()?
}

async fn git_bash(bin: &Path, env: &HashMap<String, String>, process: Process) -> Option<String> {
    let (windows_pid, rows) = tokio::join!(
        idle_git_bash(process),
        git_command(bin, env, "ps.exe", &["-e", "-l"])
    );
    let windows_pid = windows_pid?;
    let msys_pid = msys_pid(&rows?, windows_pid)?;
    let link = git_command(
        bin,
        env,
        "readlink.exe",
        &[&format!("/proc/{msys_pid}/cwd")],
    )
    .await?;
    let posix = without_final_newline(&link);
    if !posix.starts_with('/')
        || posix.bytes().any(|byte| byte < 32 || byte == 127)
        || ["/dev", "/proc"].iter().any(|prefix| {
            posix == *prefix
                || posix
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    {
        return None;
    }
    let output = git_command(bin, env, "cygpath.exe", &["-w", "--", posix]).await?;
    let cwd = without_final_newline(&output);
    if !below_path_limit(cwd)
        || cwd.bytes().any(|byte| b"<>\"|?*".contains(&byte))
        || !matches!(cwd.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic())
    {
        return None;
    }
    let meta = tokio::fs::metadata(cwd).await.ok()?;
    (meta.is_dir() && idle_git_bash(process).await == Some(windows_pid)).then(|| cwd.into())
}

fn without_final_newline(value: &str) -> &str {
    value
        .strip_suffix("\r\n")
        .or_else(|| value.strip_suffix('\n'))
        .unwrap_or(value)
}

fn msys_pid(stdout: &str, windows_pid: u32) -> Option<u32> {
    let windows_pid = windows_pid.to_string();
    let rows = stdout
        .lines()
        .map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|fields| fields.len() >= 8 && positive_pid(fields[0]).is_some())
        .collect::<Vec<_>>();
    let mut matching = rows
        .iter()
        .filter(|fields| fields[3] == windows_pid && fields[7] == "/usr/bin/bash");
    let pid = matching.next()?[0];
    if matching.next().is_some() || rows.iter().any(|fields| fields[1] == pid) {
        return None;
    }
    positive_pid(pid)
}

fn positive_pid(value: &str) -> Option<u32> {
    (!value.starts_with('0') && value.bytes().all(|byte| byte.is_ascii_digit()))
        .then(|| value.parse().ok())
        .flatten()
}

async fn cygwin(
    executable: &Path,
    ps: &Path,
    env: &HashMap<String, String>,
    windows_pid: u32,
    operation: &str,
    path: &str,
) -> Result<Reply, &'static str> {
    let pid = idle_cygwin(ps, env, windows_pid).await?;
    let mut escaped = String::with_capacity(path.len() * 4);
    for byte in path.bytes() {
        write!(&mut escaped, "\\x{byte:02x}").expect("Writing to String cannot fail");
    }
    let escaped = if escaped.is_empty() { "-" } else { &escaped };
    // Both program and options are fixed; the guest script receives only a numeric PID and encoded pathname.
    let mut command = command(executable, env);
    command.args([
        "--noprofile",
        "--norc",
        "-p",
        "-c",
        CYGWIN_SCRIPT,
        "netcatty-directory",
        &pid.to_string(),
        operation,
        escaped,
    ]);
    let (status, bytes) = windows::run(command, 512 * 1024, Duration::from_secs(2))
        .await
        .map_err(|_| "readFailed")?;
    match status.code() {
        Some(0) => {}
        Some(3) => return Err("unavailable"),
        Some(5) => return Err("accessDenied"),
        _ => return Err("readFailed"),
    }
    if operation != "cwd" && idle_cygwin(ps, env, windows_pid).await? != pid {
        return Err("unavailable");
    }
    let output = std::str::from_utf8(&bytes).map_err(|_| "readFailed")?;
    let mut fields = output.strip_suffix('\0').ok_or("readFailed")?.split('\0');
    let (started, cwd) = (
        fields.next().ok_or("unavailable")?,
        fields.next().ok_or("unavailable")?,
    );
    let mut reply = Reply {
        identity: Some(format!("{pid}:{started}")),
        cwd: Some(cwd.into()),
        ..Default::default()
    };
    match operation {
        "list" => {
            reply.files = Some(Value::Array(
                fields
                    .map(|name| json!({"name":name,"type":"directory"}))
                    .collect(),
            ))
        }
        "realpath" => reply.path = fields.next().map(str::to_owned),
        _ => {}
    }
    Ok(reply)
}

async fn idle_cygwin(
    ps: &Path,
    env: &HashMap<String, String>,
    windows_pid: u32,
) -> Result<u32, &'static str> {
    let mut command = command(ps, env);
    command.args(["-e", "-l"]);
    let (status, bytes) = windows::run(command, 512 * 1024, Duration::from_secs(2))
        .await
        .map_err(|_| "readFailed")?;
    if !status.success() {
        return Err("readFailed");
    }
    cygwin_pid(&String::from_utf8_lossy(&bytes), windows_pid).ok_or("unavailable")
}

fn cygwin_pid(stdout: &str, windows_pid: u32) -> Option<u32> {
    static ROW: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\s*([SIO]?)\s*([1-9][0-9]*)\s+([0-9]+)\s+[0-9]+\s+([0-9]+)\s+(\S+)\s+[0-9]+\s+\S+\s+(.+)$").expect("valid Cygwin process row pattern")
    });
    let rows = stdout
        .lines()
        .filter_map(|line| ROW.captures(line).map(|matches| matches.extract::<6>().1))
        .collect::<Vec<_>>();
    let mut matching = rows
        .iter()
        .filter(|[_, _, _, winpid, _, _]| winpid.parse::<u32>() == Ok(windows_pid));
    let [status, pid, _, _, tty, executable] = *matching.next()?;
    if matching.next().is_some()
        || !status.is_empty()
        || !matches!(executable, "/usr/bin/bash" | "/bin/bash")
        || rows.iter().any(|[_, other, parent, _, other_tty, _]| {
            *other != pid && (*parent == pid || (tty != "?" && tty == *other_tty))
        })
    {
        return None;
    }
    positive_pid(pid)
}
