mod probe;
mod stream;

use std::collections::HashMap;
use std::fmt::Write as _;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

use base64::{
    Engine as _, alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
};
use netcatty_windows_webview::processes::Process;
use regex::RegexSet;
use ring::rand::{SecureRandom, SystemRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::temp_dirs::TempDirs;

const PS_PREFIX: &str = "\x1b]633;P;NetcattyDirectory=";
const CMD_PREFIX: &str = "\x1b]633;P;NetcattyCmdDirectory=";
const MAX_SEQUENCE: u64 = 9_007_199_254_740_991;
const POWERSHELL_SCRIPT: &str =
    include_str!("../../../../electron/bridges/shellIntegration/directory.ps1");
const BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(DecodePaddingMode::Indifferent)
        .with_decode_allow_trailing_bits(true),
);

pub(super) struct Prepared {
    pub args: Vec<String>,
    pub env: HashMap<String, String>,
    reader: Reader,
}

enum Reader {
    PowerShell {
        nonce: String,
        _bootstrap: tempfile::TempDir,
    },
    Cmd {
        nonce: String,
        home: Option<String>,
    },
    External {
        probe: probe::Probe,
        env: HashMap<String, String>,
    },
}

pub(super) struct Directory {
    reader: Reader,
    pid: u32,
    process: Option<Process>,
    state: Mutex<State>,
    querying: tokio::sync::Mutex<()>,
}

#[derive(Default)]
struct State {
    stream: stream::ReportStream,
    sequence: u64,
    revision: u64,
    location: Option<Location>,
    identity: String,
    generation: CancellationToken,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Location {
    provider: String,
    cwd: Option<String>,
    home: Option<String>,
    revision: u64,
    shell_kind: &'static str,
    path_flavor: &'static str,
}

#[derive(Deserialize)]
struct PowerShellReport {
    version: u32,
    nonce: String,
    pid: u32,
    sequence: u64,
    provider: String,
    cwd: Option<String>,
    home: Option<String>,
}

impl Prepared {
    pub(super) fn bind(self, pid: Option<u32>) -> Option<Directory> {
        let pid = pid?;
        let process = matches!(&self.reader, Reader::Cmd { .. } | Reader::External { .. })
            .then(|| Process::open(pid))
            .flatten();
        Some(Directory {
            reader: self.reader,
            process,
            pid,
            state: Mutex::default(),
            querying: tokio::sync::Mutex::default(),
        })
    }
}

impl Directory {
    pub(super) fn consume(&self, input: &str) -> String {
        let mut state = self.state.lock().unwrap();
        let State {
            stream,
            sequence,
            revision,
            location,
            ..
        } = &mut *state;
        match &self.reader {
            Reader::PowerShell { nonce, .. } => stream.consume(PS_PREFIX, input, |payload| {
                let Some(report) = powershell_report(payload) else {
                    return;
                };
                if report.version != 1
                    || report.nonce != *nonce
                    || report.pid != self.pid
                    || !(1..=MAX_SEQUENCE).contains(&report.sequence)
                    || report.sequence <= *sequence
                    || report.provider.encode_utf16().take(129).count() > 128
                {
                    return;
                }
                let cwd = if report.provider == "FileSystem" {
                    let Some(cwd) = report.cwd.filter(|value| native_path(value)) else {
                        return;
                    };
                    Some(cwd)
                } else {
                    None
                };
                *sequence = report.sequence;
                *revision += 1;
                *location = Some(Location {
                    provider: report.provider,
                    cwd,
                    home: report.home.filter(|value| native_path(value)),
                    revision: *revision,
                    shell_kind: "powershell",
                    path_flavor: "win32",
                });
            }),
            Reader::Cmd { nonce, home } => stream.consume(CMD_PREFIX, input, |payload| {
                let Some((header, cwd)) = payload.split_once(';') else {
                    return;
                };
                if header != nonce {
                    return;
                }
                *location = drive_path(cwd).then(|| {
                    *revision += 1;
                    Location {
                        provider: "FileSystem".into(),
                        cwd: Some(cwd.to_owned()),
                        home: home.clone(),
                        revision: *revision,
                        shell_kind: "cmd",
                        path_flavor: "win32",
                    }
                });
            }),
            Reader::External { .. } => input.to_owned(),
        }
    }

    pub(super) fn observe_input(&self, bytes: &[u8]) {
        if bytes
            .iter()
            .any(|byte| matches!(byte, b'\r' | b'\n' | b'\x03'))
            && !is_terminal_report(bytes)
        {
            self.invalidate();
        }
    }

    pub(super) fn invalidate(&self) {
        let mut state = self.state.lock().unwrap();
        state.location = None;
        state.generation.cancel();
        state.generation = CancellationToken::new();
    }

    pub(super) async fn read(&self) -> Value {
        match &self.reader {
            Reader::PowerShell { .. } => self.state.lock().unwrap().location.as_ref().map_or_else(
                || unavailable("PowerShell directory integration is not ready"),
                pwd_reply,
            ),
            Reader::Cmd { .. } => {
                let location = self.state.lock().unwrap().location.clone();
                if let (Some(location), Some(process)) = (location, self.process) {
                    let check = tauri::async_runtime::spawn_blocking(move || {
                        process.idle_shell("cmd.exe", false).is_some()
                    });
                    if matches!(
                        tokio::time::timeout(std::time::Duration::from_secs(3), check).await,
                        Ok(Ok(true))
                    ) && self
                        .state
                        .lock()
                        .unwrap()
                        .location
                        .as_ref()
                        .is_some_and(|current| current.revision == location.revision)
                    {
                        return pwd_reply(&location);
                    }
                }
                unavailable("CMD directory integration is not ready")
            }
            Reader::External { .. } => self.query("cwd", "").await,
        }
    }

    pub(super) async fn read_path(&self, operation: &str, path: &str) -> Value {
        if let Reader::External { probe, .. } = &self.reader
            && probe.posix()
            && probe.validate_posix(path)
            && matches!(operation, "list" | "realpath")
        {
            return self.query(operation, path).await;
        }
        path_unavailable()
    }

    async fn query(&self, operation: &str, path: &str) -> Value {
        let (Reader::External { probe, env }, Some(process)) = (&self.reader, self.process) else {
            return path_unavailable();
        };
        let (generation, revision) = {
            let state = self.state.lock().unwrap();
            (state.generation.clone(), state.revision)
        };
        let _query = tokio::select! {
            biased;
            () = generation.cancelled() => return path_unavailable(),
            guard = self.querying.lock() => guard,
        };
        let identity = {
            let state = self.state.lock().unwrap();
            if operation == "cwd"
                && let Some(location) = &state.location
                && location.revision > revision
            {
                return if generation.is_cancelled() {
                    path_unavailable()
                } else {
                    pwd_reply(location)
                };
            }
            state.identity.clone()
        };
        let result = tokio::select! {
            biased;
            () = generation.cancelled() => return path_unavailable(),
            result = probe.query(process, env, operation, &identity, path) => result,
        };
        let mut state = self.state.lock().unwrap();
        if generation.is_cancelled() {
            return path_unavailable();
        }
        let result = match result {
            Ok(result) => result,
            Err(error) => return unavailable(error),
        };
        if let Some(error) = result.error {
            return match error.as_str() {
                "readFailed" | "accessDenied" => unavailable(&error),
                _ => path_unavailable(),
            };
        }
        let Some(cwd) = result.cwd else {
            return path_unavailable();
        };
        if probe.posix() {
            let Some(actual) = result.identity.filter(|actual| valid_identity(actual)) else {
                return path_unavailable();
            };
            if (!identity.is_empty() && actual != identity) || !probe.validate_posix(&cwd) {
                return path_unavailable();
            }
            state.identity = actual;
        }
        let home = result.home.filter(|home| probe.validate_posix(home));
        match operation {
            "list" => result.files.map_or_else(
                path_unavailable,
                |files| json!({"success":true,"files":files,"home":home}),
            ),
            "realpath" => result
                .path
                .filter(|path| probe.validate_posix(path))
                .map_or_else(path_unavailable, |path| json!({"success":true,"path":path})),
            _ => {
                state.revision += 1;
                let location = Location {
                    provider: "FileSystem".into(),
                    cwd: Some(cwd),
                    home,
                    revision: state.revision,
                    shell_kind: probe.shell_kind(),
                    path_flavor: if probe.posix() { "posix" } else { "win32" },
                };
                let reply = pwd_reply(&location);
                state.location = Some(location);
                reply
            }
        }
    }
}

pub(super) fn prepare(
    shell: &str,
    args: &[String],
    env: &HashMap<String, String>,
    temp: &TempDirs,
) -> Option<Prepared> {
    let name = Path::new(shell).file_name()?.to_str()?.to_ascii_lowercase();
    let all = |allowed: &[&str]| {
        args.iter().all(|arg| {
            allowed
                .iter()
                .any(|allowed| arg.eq_ignore_ascii_case(allowed))
        })
    };
    if matches!(
        name.as_str(),
        "powershell" | "powershell.exe" | "pwsh" | "pwsh.exe"
    ) && all(&["-NoLogo", "-NoProfile", "-NoExit"])
    {
        let nonce = nonce::<32>()?;
        let bootstrap = temp.workspace("powershell-directory").ok()?;
        let file = bootstrap.path().join("directory.ps1");
        let quoted = quote_powershell(file.to_str()?);
        std::fs::write(file, format!("\u{feff}{POWERSHELL_SCRIPT}")).ok()?;
        let mut args = args.to_vec();
        if !args.iter().any(|arg| arg.eq_ignore_ascii_case("-NoExit")) {
            args.push("-NoExit".into());
        }
        args.extend(["-Command".into(), format!(". '{quoted}'")]);
        let env = HashMap::from([("NETCATTY_DIRECTORY_NONCE".into(), nonce.clone())]);
        return Some(Prepared {
            args,
            env,
            reader: Reader::PowerShell {
                nonce,
                _bootstrap: bootstrap,
            },
        });
    }
    if matches!(name.as_str(), "cmd" | "cmd.exe") && all(&["/d", "/q", "/e:on", "/v:on", "/v:off"])
    {
        let nonce = nonce::<32>()?;
        let prompt = env
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case("prompt"))
            .map(|(key, value)| (key.clone(), value.clone()))
            .or_else(|| {
                std::env::var("PROMPT")
                    .ok()
                    .map(|value| ("PROMPT".into(), value))
            });
        let (key, prompt) = prompt.unwrap_or_else(|| ("PROMPT".into(), String::new()));
        let prompt = if prompt.is_empty() { "$P$G" } else { &prompt };
        let env = HashMap::from([(
            key,
            format!("$E]633;P;NetcattyCmdDirectory={nonce};$P$E\\{prompt}"),
        )]);
        let home = dirs::home_dir()
            .and_then(|path| path.into_os_string().into_string().ok())
            .filter(|value| drive_path(value));
        return Some(Prepared {
            args: args.to_vec(),
            env,
            reader: Reader::Cmd { nonce, home },
        });
    }
    let (probe, overrides) = probe::Probe::prepare(shell, args, env)?;
    Some(Prepared {
        args: args.to_vec(),
        env: overrides,
        reader: Reader::External {
            probe,
            env: env.clone(),
        },
    })
}

fn quote_powershell(path: &str) -> String {
    let mut quoted = String::with_capacity(path.len());
    for ch in path.chars() {
        quoted.push(ch);
        if matches!(ch, '\'' | '\u{2018}'..='\u{201b}') {
            quoted.push(ch);
        }
    }
    quoted
}

fn pwd_reply(location: &Location) -> Value {
    match &location.cwd {
        Some(cwd) => json!({"success": true, "cwd": cwd, "directoryState": location}),
        None => {
            json!({"success": false, "error": "PowerShell location is not a filesystem", "directoryState": location})
        }
    }
}

pub(super) fn unavailable(reason: &str) -> Value {
    json!({"success": false, "error": reason})
}

pub(super) fn path_unavailable() -> Value {
    unavailable("unavailable")
}

fn nonce<const N: usize>() -> Option<String> {
    let mut bytes = [0; N];
    SystemRandom::new().fill(&mut bytes).ok()?;
    let mut hex = String::with_capacity(N * 2);
    for byte in bytes {
        write!(&mut hex, "{byte:02x}").expect("Writing to String cannot fail");
    }
    Some(hex)
}

fn powershell_report(payload: &str) -> Option<PowerShellReport> {
    if payload.starts_with('=') {
        return None;
    }
    let bytes = BASE64.decode(payload).ok()?;
    serde_json::from_str(&String::from_utf8_lossy(&bytes)).ok()
}

fn below_path_limit(value: &str) -> bool {
    value.encode_utf16().take(8193).count() <= 8192
        && !value.bytes().any(|byte| byte < 32 || byte == 127)
}

fn valid_identity(identity: &str) -> bool {
    identity.split_once(':').is_some_and(|(pid, start)| {
        [pid, start]
            .into_iter()
            .all(|value| !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit()))
    })
}

fn drive_path(value: &str) -> bool {
    below_path_limit(value)
        && matches!(value.as_bytes(), [drive, b':', b'\\', rest @ ..]
        if drive.is_ascii_alphabetic() && !rest.iter().any(|byte| b"<>\"|?*/:".contains(byte)))
}

fn native_path(value: &str) -> bool {
    if !below_path_limit(value) {
        return false;
    }
    if matches!(value.as_bytes(), [drive, b':', b'\\' | b'/', ..] if drive.is_ascii_alphabetic()) {
        return true;
    }
    let Some(unc) = value.strip_prefix("\\\\") else {
        return false;
    };
    let mut parts = unc.split('\\');
    matches!((parts.next(), parts.next()), (Some(server), Some(share))
        if !server.is_empty() && !matches!(server, "?" | ".") && !share.is_empty())
}

fn is_terminal_report(bytes: &[u8]) -> bool {
    static REPORT: LazyLock<RegexSet> = LazyLock::new(|| {
        RegexSet::new([
        r"\A\x1b\[[IO]\z", r"\A\x1b\[[?>]?[0-9;]*[Rcn]\z", r"\A\x1b\[\?[0-9]+u\z",
        r"\A\x1b\[\??[0-9]+;[0-4]\$y\z", r"\A\x1b\[[468];[0-9]+;[0-9]+t\z",
        r"(?i)\A\x1b\](?:4;[0-9]{1,3}|1[012]);rgb:[0-9a-f]{1,4}/[0-9a-f]{1,4}/[0-9a-f]{1,4}(?:\x07|\x1b\\)\z",
        r"(?s)\A\x1bP.*\x1b\\\z",
    ]).expect("valid terminal report patterns")
    });
    std::str::from_utf8(bytes).is_ok_and(|text| REPORT.is_match(text))
}
