use std::{
    future::Future,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use russh::{Channel, ChannelMsg, Sig, client};
use tokio::time::{sleep, timeout};

use super::{Transport, message};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const OUTPUT_LIMIT: usize = 64 * 1024;

pub(super) fn validate_path(value: &str) -> Result<(), String> {
    if value.is_empty() || value.contains(['\0', '\r', '\n']) {
        return Err("Remote path is empty or contains a line break".into());
    }
    Ok(())
}

pub(super) fn quote_path(value: &str, gb18030: bool) -> String {
    if !gb18030 {
        return format!("'{}'", value.replace('\'', "'\\''"));
    }
    let base64 = STANDARD.encode(encoding_rs::GB18030.encode(value).0);
    format!(
        "\"$(printf '%s' '{base64}' | base64 -d 2>/dev/null || printf '%s' '{base64}' | base64 -D 2>/dev/null || printf '%s' '{base64}' | openssl base64 -d 2>/dev/null || printf '%s' '{base64}' | openssl enc -base64 -d 2>/dev/null)\""
    )
}

pub(super) fn capture(output: &mut Vec<u8>, data: &[u8]) {
    output.extend_from_slice(&data[..data.len().min(OUTPUT_LIMIT.saturating_sub(output.len()))]);
}

pub(super) async fn open(
    transport: &Transport,
    command: String,
) -> Result<Channel<client::Msg>, String> {
    open_with_timeout(transport, command, OPEN_TIMEOUT).await
}

async fn open_with_timeout(
    transport: &Transport,
    command: String,
    limit: Duration,
) -> Result<Channel<client::Msg>, String> {
    let mut channel = timeout(limit, transport.connection.channel_open_session())
        .await
        .map_err(|_| "Timed out opening the SSH command channel")?
        .map_err(message)?;
    let opened = timeout(limit, async {
        channel.exec(true, command).await.map_err(message)?;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => return Ok(()),
                Some(ChannelMsg::Failure | ChannelMsg::Close) | None => {
                    return Err("The remote host refused the SSH command".to_owned());
                }
                _ => {}
            }
        }
    })
    .await;
    match opened {
        Ok(Ok(())) => Ok(channel),
        Ok(Err(error)) => {
            let _ = timeout(Duration::from_secs(2), channel.close()).await;
            Err(error)
        }
        Err(_) => {
            let _ = timeout(Duration::from_secs(2), channel.close()).await;
            Err("Timed out starting the SSH command".into())
        }
    }
}

pub(super) async fn terminate(channel: &Channel<client::Msg>) {
    let _ = timeout(Duration::from_secs(3), async {
        let _ = channel.signal(Sig::TERM).await;
        let _ = channel.close().await;
    })
    .await;
}

pub(super) async fn run(
    transport: &Transport,
    command: String,
    run_timeout: Duration,
    capture_stdout: bool,
) -> Result<String, String> {
    run_cancellable(
        transport,
        command,
        run_timeout,
        capture_stdout,
        std::future::pending(),
    )
    .await
    .map(Option::unwrap_or_default)
}

pub(super) async fn run_cancellable(
    transport: &Transport,
    command: String,
    run_timeout: Duration,
    capture_stdout: bool,
    cancellation: impl Future<Output = ()>,
) -> Result<Option<String>, String> {
    run_capture(
        transport,
        command,
        (OPEN_TIMEOUT, run_timeout),
        capture_stdout.then_some(OUTPUT_LIMIT),
        None,
        cancellation,
    )
    .await
    .and_then(check_status)
    .map(|output| output.map(|result| String::from_utf8_lossy(&result.stdout).into_owned()))
}

pub(super) async fn run_bytes(
    transport: &Transport,
    command: String,
    maximum: usize,
    run_timeout: Duration,
) -> Result<Vec<u8>, String> {
    run_capture(
        transport,
        command,
        (OPEN_TIMEOUT, run_timeout),
        Some(maximum),
        None,
        std::future::pending(),
    )
    .await
    .and_then(check_status)
    .map(|output| output.map(|result| result.stdout).unwrap_or_default())
}

pub(super) struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub response_latency_ms: u64,
    pub code: Option<u32>,
}

pub(super) async fn collect_bounded(
    transport: &Transport,
    command: String,
    limit: Duration,
    maximum: usize,
    cancel: impl Future<Output = ()>,
) -> Result<Option<Captured>, String> {
    run_capture(
        transport,
        command,
        (limit, limit),
        Some(maximum),
        None,
        cancel,
    )
    .await
    .and_then(check_status)
}

pub(super) async fn run_system_command(
    transport: &Transport,
    command: String,
    limit: Duration,
    maximum: usize,
    stdin: Option<&[u8]>,
    cancel: impl Future<Output = ()>,
) -> Result<Option<Captured>, String> {
    run_capture(
        transport,
        command,
        (limit.min(OPEN_TIMEOUT), limit),
        Some(maximum),
        stdin,
        cancel,
    )
    .await
}

async fn run_capture(
    transport: &Transport,
    command: String,
    (open_timeout, run_timeout): (Duration, Duration),
    stdout_limit: Option<usize>,
    stdin: Option<&[u8]>,
    cancellation: impl Future<Output = ()>,
) -> Result<Option<Captured>, String> {
    tokio::pin!(cancellation);
    let began = Instant::now();
    let mut channel = open_with_timeout(transport, command, open_timeout).await?;
    let response_latency_ms = began.elapsed().as_millis().try_into().unwrap_or(u64::MAX);
    if let Some(input) = stdin {
        let written = timeout(run_timeout, async {
            channel.data_bytes(input.to_vec()).await?;
            channel.eof().await
        })
        .await;
        if !matches!(written, Ok(Ok(()))) {
            terminate(&channel).await;
            return Err("Could not send SSH command input".into());
        }
    }
    let deadline = sleep(run_timeout);
    tokio::pin!(deadline);
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    let mut status = None;
    loop {
        let message = tokio::select! {
            biased;
            () = &mut cancellation => {
                stop_and_wait(&mut channel).await;
                return Ok(None);
            }
            () = &mut deadline => {
                stop_and_wait(&mut channel).await;
                return Err("Remote command timed out".into());
            }
            message = channel.wait() => message,
        };
        match message {
            Some(ChannelMsg::Data { data }) if stdout_limit.is_some() => {
                if data.len()
                    > stdout_limit
                        .unwrap_or_default()
                        .saturating_sub(stdout.len())
                {
                    terminate(&channel).await;
                    return Err("Remote command output is too large".into());
                }
                stdout.extend_from_slice(&data);
            }
            Some(ChannelMsg::ExtendedData { data, .. }) => capture(&mut stderr, &data),
            Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
            Some(ChannelMsg::ExitSignal { signal_name, .. }) => {
                return Err(format!(
                    "The remote command was terminated by {signal_name:?}"
                ));
            }
            Some(ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    Ok(Some(Captured {
        stdout,
        stderr,
        response_latency_ms,
        code: status,
    }))
}

fn check_status(output: Option<Captured>) -> Result<Option<Captured>, String> {
    let Some(output) = output else {
        return Ok(None);
    };
    match output.code {
        Some(0) => Ok(Some(output)),
        Some(code) => {
            let detail = String::from_utf8_lossy(&output.stderr);
            Err(format!(
                "Remote command exited with code {code}: {}",
                detail.trim()
            ))
        }
        None => Err("The remote command closed without an exit status".into()),
    }
}

async fn stop_and_wait(channel: &mut Channel<client::Msg>) {
    let _ = timeout(Duration::from_secs(6), async {
        let _ = channel.signal(Sig::TERM).await;
        loop {
            if matches!(channel.wait().await, Some(ChannelMsg::Close) | None) {
                return;
            }
        }
    })
    .await;
    let _ = timeout(Duration::from_secs(2), channel.close()).await;
}
