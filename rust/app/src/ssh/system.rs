mod accelerators;
mod containers;
mod kube;
mod ports;
mod processes;
mod services;
pub(crate) mod tmux;

use std::{process::Stdio, sync::Arc, time::Duration};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::Command,
    time::timeout,
};

use super::{RemoteSession, SshSessions, exec, message};
use crate::{app_lock::AppLock, terminal::Terminals};

const MIB: usize = 1024 * 1024;

#[derive(Deserialize)]
#[serde(
    tag = "operation",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Operation {
    Probe,
    Processes,
    Signal {
        pid: u32,
        signal: Option<String>,
        nice: Option<f64>,
    },
    Osc7 {
        command: String,
    },
    Services,
    Ports,
    Accelerators,
    Containers {
        runtime: Option<String>,
        #[serde(flatten)]
        request: containers::Request,
    },
    Kubectl {
        #[serde(flatten)]
        request: kube::Request,
    },
    Tmux {
        #[serde(flatten)]
        request: tmux::Request,
    },
    Service {
        unit_name: String,
        action: String,
        scope: Option<String>,
    },
}

enum Target {
    Local(Arc<tmux::TmuxCache>),
    Ssh(Arc<RemoteSession>),
}

struct Output {
    stdout: String,
    stderr: String,
    code: Option<i64>,
}

impl Output {
    fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    fn error(&self, fallback: &str) -> String {
        let detail = self.stderr.trim();
        if detail.is_empty() {
            format!(
                "{fallback} with exit code {}",
                self.code
                    .map_or_else(|| "unknown".into(), |code| code.to_string())
            )
        } else {
            detail.into()
        }
    }
}

impl Target {
    fn resolve(window: &WebviewWindow, session_id: &str) -> Result<Self, String> {
        window.state::<AppLock>().require_unlocked()?;
        if session_id.is_empty() {
            return Err("Missing sessionId".into());
        }
        if let Some(session) = window
            .state::<SshSessions>()
            .get(window.label(), session_id)
        {
            return Ok(Self::Ssh(session));
        }
        if let Some(cache) = window
            .state::<Terminals>()
            .tmux_cache(window.label(), session_id)
        {
            return Ok(Self::Local(cache));
        }
        Err("Session not found or not connected".into())
    }

    fn is_windows(&self) -> bool {
        cfg!(windows) && matches!(self, Self::Local(_))
    }

    fn sudo_password(&self) -> Option<&str> {
        match self {
            Self::Local(_) => None,
            Self::Ssh(session) => session.sudo_password.as_deref(),
        }
    }

    async fn run_cli(
        &self,
        binary: &str,
        args: &[String],
        seconds: u64,
        input: Option<&str>,
    ) -> Result<Output, String> {
        match self {
            Self::Local(_) => {
                let mut command = Command::new(binary);
                command.args(args);
                run_process(command, Duration::from_secs(seconds), 10 * MIB, input).await
            }
            Self::Ssh(_) => {
                let parts = std::iter::once(binary).chain(args.iter().map(String::as_str));
                let command = parts
                    .map(|part| exec::quote_path(part, false))
                    .collect::<Vec<_>>()
                    .join(" ");
                self.run(sh(&format!("exec {command}")), seconds, 10 * MIB, input)
                    .await
            }
        }
    }

    async fn run(
        &self,
        command: String,
        seconds: u64,
        maximum: usize,
        input: Option<&str>,
    ) -> Result<Output, String> {
        let duration = Duration::from_secs(seconds);
        match self {
            Self::Local(_) => run_local(&command, duration, maximum, input).await,
            Self::Ssh(session) => {
                let transport = session
                    .transport
                    .get()
                    .ok_or("Session not found or not connected")?;
                if transport.single_channel {
                    return Err("Remote SSH server does not support extra exec channels".into());
                }
                let mut stop = session.stop.subscribe();
                let mut stopped = session.stopped.subscribe();
                let _guard = tokio::select! {
                    biased;
                    _ = stop.wait_for(|closed| *closed) => return Err("Session closed".into()),
                    _ = stopped.wait_for(|closed| *closed) => return Err("Session closed".into()),
                    guard = session.system_commands.lock() => guard,
                };
                let captured = exec::run_system_command(
                    transport,
                    command,
                    duration,
                    maximum,
                    input.map(str::as_bytes),
                    async {
                        tokio::select! {
                            _ = stop.wait_for(|closed| *closed) => (),
                            _ = stopped.wait_for(|closed| *closed) => (),
                        }
                    },
                )
                .await?
                .ok_or("Session closed")?;
                Ok(Output {
                    stdout: String::from_utf8_lossy(&captured.stdout).into_owned(),
                    stderr: String::from_utf8_lossy(&captured.stderr).into_owned(),
                    code: captured.code.map(i64::from).or(Some(0)),
                })
            }
        }
    }
}

async fn read_output(reader: impl AsyncRead + Unpin, maximum: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(maximum as u64 + 1)
        .read_to_end(&mut bytes)
        .await
        .map_err(message)?;
    if bytes.len() > maximum {
        return Err("Local command output is too large".into());
    }
    Ok(bytes)
}

async fn run_local(
    script: &str,
    duration: Duration,
    maximum: usize,
    input: Option<&str>,
) -> Result<Output, String> {
    #[cfg(windows)]
    let command = {
        let mut command = Command::new("powershell.exe");
        command
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!(
                "[Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); {script}"
            ));
        command
    };
    #[cfg(not(windows))]
    let command = {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    };
    run_process(command, duration, maximum, input).await
}

async fn run_process(
    mut command: Command,
    duration: Duration,
    maximum: usize,
    input: Option<&str>,
) -> Result<Output, String> {
    #[cfg(windows)]
    command.creation_flags(0x08000000); // CREATE_NO_WINDOW
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(message)?;
    let stdout = child.stdout.take().ok_or("Missing command stdout")?;
    let stderr = child.stderr.take().ok_or("Missing command stderr")?;
    let stdin = child.stdin.take();
    let (stdout, stderr, status, ()) = timeout(duration, async {
        tokio::try_join!(
            read_output(stdout, maximum),
            read_output(stderr, MIB),
            async { child.wait().await.map_err(message) },
            async {
                if let (Some(input), Some(mut stdin)) = (input, stdin) {
                    stdin.write_all(input.as_bytes()).await.map_err(message)?;
                }
                Ok(())
            },
        )
    })
    .await
    .map_err(|_| "Local command timed out")??;
    Ok(Output {
        stdout: String::from_utf8_lossy(&stdout).into_owned(),
        stderr: String::from_utf8_lossy(&stderr).into_owned(),
        code: status.code().map(i64::from),
    })
}

fn sh(script: &str) -> String {
    format!("exec sh -c {}", exec::quote_path(script, false))
}

const PROBE_POSIX: &str = r#"
printf '%s\n' "__NC_OS__=$(uname -s)"
command -v tmux >/dev/null 2>&1 && printf '%s\n' __NC_TMUX__=1
command -v docker >/dev/null 2>&1 && printf '%s\n' __NC_DOCKER__=1
command -v podman >/dev/null 2>&1 && printf '%s\n' __NC_PODMAN__=1
if command -v nerdctl >/dev/null 2>&1; then
  error=$( { if command -v timeout >/dev/null 2>&1; then timeout 3 nerdctl info; else nerdctl info; fi; } 2>&1 >/dev/null )
  if [ "$?" -eq 0 ] || printf '%s\n' "$error" | grep -qi 'permission denied'; then printf '%s\n' __NC_NERDCTL__=1; fi
fi
command -v kubectl >/dev/null 2>&1 && printf '%s\n' __NC_KUBECTL__=1
command -v nvidia-smi >/dev/null 2>&1 && printf '%s\n' __NC_NVIDIA_SMI__=1
command -v npu-smi >/dev/null 2>&1 && printf '%s\n' __NC_NPU_SMI__=1
command -v ss >/dev/null 2>&1 && printf '%s\n' __NC_SS__=1
command -v netstat >/dev/null 2>&1 && printf '%s\n' __NC_NETSTAT__=1
command -v lsof >/dev/null 2>&1 && printf '%s\n' __NC_LSOF__=1
command -v systemctl >/dev/null 2>&1 && printf '%s\n' __NC_SYSTEMCTL__=1
exit 0
"#;

const PROBE_WINDOWS: &str = r#"
Write-Output '__NC_OS__=Windows', '__NC_NETSTAT__=1'
if (Get-Command docker -ErrorAction SilentlyContinue) {
    docker info 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { Write-Output '__NC_DOCKER__=1' }
}
if (Get-Command nerdctl -ErrorAction SilentlyContinue) {
    nerdctl info 2>$null | Out-Null
    if ($LASTEXITCODE -eq 0) { Write-Output '__NC_NERDCTL__=1' }
}
$commands = @{ 'tmux'='TMUX'; 'podman'='PODMAN'; 'kubectl'='KUBECTL'; 'nvidia-smi'='NVIDIA_SMI'; 'npu-smi'='NPU_SMI'; 'ss'='SS'; 'lsof'='LSOF'; 'systemctl'='SYSTEMCTL' }
foreach ($tool in $commands.Keys) {
    if (Get-Command $tool -ErrorAction SilentlyContinue) { Write-Output ('__NC_' + $commands[$tool] + '__=1') }
}
"#;

async fn probe(target: &Target) -> Result<Value, String> {
    let command = if target.is_windows() {
        PROBE_WINDOWS.into()
    } else {
        sh(PROBE_POSIX)
    };
    let result = target.run(command, 8, MIB, None).await?;
    if !result.succeeded() {
        return Err(result.error("Probe failed"));
    }
    let os = result
        .stdout
        .lines()
        .find_map(|line| line.strip_prefix("__NC_OS__="))
        .unwrap_or_default()
        .to_ascii_lowercase();
    let os = if os.contains("linux") {
        "linux"
    } else if os.contains("darwin") {
        "darwin"
    } else if os.contains("windows") || os.contains("mingw") {
        "win32"
    } else {
        "unknown"
    };
    let flag = |name| result.stdout.lines().any(|line| line == name);
    Ok(json!({ "success": true, "capabilities": {
        "targetOs": os,
        "hasTmux": flag("__NC_TMUX__=1"),
        "hasDocker": flag("__NC_DOCKER__=1"),
        "hasPodman": flag("__NC_PODMAN__=1"),
        "hasNerdctl": flag("__NC_NERDCTL__=1"),
        "hasKubectl": flag("__NC_KUBECTL__=1"),
        "hasNvidiaSmi": flag("__NC_NVIDIA_SMI__=1"),
        "hasNpuSmi": flag("__NC_NPU_SMI__=1"),
        "hasSs": flag("__NC_SS__=1"),
        "hasNetstat": flag("__NC_NETSTAT__=1"),
        "hasLsof": flag("__NC_LSOF__=1"),
        "hasSystemctl": flag("__NC_SYSTEMCTL__=1"),
        "probedAt": chrono::Utc::now().timestamp_millis(),
    }}))
}

async fn osc7(target: &Target, command: String) -> Result<Value, String> {
    if command.trim().is_empty() {
        return Err("Missing sessionId or command".into());
    }
    let result = target.run(command, 10, 10 * MIB, None).await?;
    let mut response = json!({"success": result.succeeded(), "stdout": result.stdout, "stderr": result.stderr, "code": result.code});
    if !result.succeeded() {
        response["error"] = json!(result.error("Directory tracking setup failed"));
    }
    Ok(response)
}

#[tauri::command]
pub async fn system_operation(
    window: WebviewWindow,
    session_id: String,
    request: Operation,
) -> Value {
    let result = async {
        let target = Target::resolve(&window, &session_id)?;
        match request {
            Operation::Probe => probe(&target).await,
            Operation::Processes => processes::list(&target).await,
            Operation::Signal { pid, signal, nice } => {
                processes::signal(&target, pid, signal, nice).await
            }
            Operation::Osc7 { command } => osc7(&target, command).await,
            Operation::Services => services::list(&target).await,
            Operation::Ports => ports::list(&target).await,
            Operation::Accelerators => accelerators::list(&target).await,
            Operation::Containers { runtime, request } => {
                containers::operate(&target, runtime.as_deref(), request).await
            }
            Operation::Kubectl { request } => kube::operate(&target, request).await,
            Operation::Tmux { request } => tmux::operate(&target, request).await,
            Operation::Service {
                unit_name,
                action,
                scope,
            } => services::action(&target, &unit_name, &action, scope.as_deref()).await,
        }
    }
    .await;
    result.unwrap_or_else(|error| json!({ "success": false, "error": error }))
}
