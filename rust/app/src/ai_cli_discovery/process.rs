//! Bounded CLI subprocess shared by native MCP registration and agent discovery.
use std::{io, path::Path, process::Stdio, sync::LazyLock, time::Duration};

use regex::Regex;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use super::environment::Environment;

const OUTPUT_LIMIT: usize = 10 * 1024 * 1024;

pub(super) struct Output {
    pub(super) stdout: String,
    pub(super) stderr: String,
    pub(super) exit_code: Option<i32>,
}

#[cfg(windows)]
impl Output {
    pub(super) fn merged(&self) -> String {
        [&self.stdout, &self.stderr]
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .into()
    }
}

pub(crate) async fn run_mcp_setup(
    path: &Path,
    arguments: &[&str],
    env: &Environment,
    timeout: Duration,
) -> Result<Value, String> {
    let output = run(path, arguments, env, timeout).await?;
    Ok(json!({"stdout":output.stdout,"stderr":output.stderr,"exitCode":output.exit_code}))
}

pub(super) async fn run(
    path: &Path,
    arguments: &[&str],
    env: &Environment,
    timeout: Duration,
) -> Result<Output, String> {
    let mut command = Command::new(path);
    command
        .args(arguments)
        .env_clear()
        .envs(env.values())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    #[cfg(windows)]
    let _job = child.raw_handle().and_then(|handle| {
        netcatty_windows_webview::processes::ProcessJob::attach(handle as isize).ok()
    });
    let stdout = child
        .stdout
        .take()
        .ok_or("Command standard output is unavailable")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("Command standard error is unavailable")?;
    let output = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), read_output(stdout), read_output(stderr))
    })
    .await
    .map_err(|_| format!("Command timed out after {}ms", timeout.as_millis()))?
    .map_err(|error| error.to_string())?;
    Ok(Output {
        stdout: output.1,
        stderr: output.2,
        exit_code: output.0.code(),
    })
}

async fn read_output(mut stream: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut buffer = [0u8; 8192];
    let mut output = Vec::new();
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let remaining = OUTPUT_LIMIT.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..count.min(remaining)]);
    }
    Ok(strip_ansi(&String::from_utf8_lossy(&output)))
}

pub(super) fn strip_ansi(text: &str) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])").unwrap()
    });
    ANSI.replace_all(text, "").into_owned()
}
