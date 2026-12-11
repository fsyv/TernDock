mod data;

use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use data::{Baseline, GpuStats, parse_gpu};
use regex::Regex;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{SshSessions, Transport, exec};

pub(super) use data::Stats;

// The queries and their field names come from the original metrics probes.
const LINUX: &str = include_str!("metrics/probes/linux.sh");
const MACOS: &str = include_str!("metrics/probes/macos.sh");
const PROCESSES_LINUX: &str = include_str!("metrics/probes/processes-linux.sh");
const PROCESSES_MACOS: &str = include_str!("metrics/probes/processes-macos.sh");
const DISKS: &str = include_str!("metrics/probes/disks.sh");
const GPU: &str = include_str!("metrics/probes/gpu.sh");
const WATCHDOG: &str = include_str!("metrics/probes/watchdog.sh");
const EXEC_LIMIT: usize = 9000;
const SAMPLE_TIMEOUT: Duration = Duration::from_secs(10);
const GPU_TIMEOUT: Duration = Duration::from_millis(2500);

#[derive(Default)]
pub(super) struct State {
    sample: tokio::sync::Mutex<Sampler>,
    gpu: Mutex<GpuCache>,
}

#[derive(Default)]
struct Sampler {
    baseline: Baseline,
    last: Option<Measurement>,
    full: Option<Measurement>,
    ping_failed: bool,
    open_timed_out: bool,
}

#[derive(Default)]
struct GpuCache {
    stats: GpuStats,
    at: u64,
    next: Option<Instant>,
    running: Option<CancellationToken>,
}

impl GpuCache {
    fn publish(&mut self, stats: GpuStats, at: u64) {
        if self.stats != stats {
            self.at = self.at.saturating_add(1).max(at);
            self.stats = stats;
        }
    }
}

#[derive(Clone)]
pub(super) struct Measurement {
    pub at: u64,
    pub stats: Stats,
}

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

pub(super) fn single_channel(software: &str) -> bool {
    static MATCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)(?:^|[^a-z0-9])(?:bhostssh|term-sshd|cloudbility|cloudlinker|russh)(?:[^a-z0-9]|$)").unwrap()
    });
    MATCH.is_match(software)
}

pub(super) fn network_device(software: &str) -> bool {
    static MATCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(?:Cisco[-_]|Huawei[-_]|VRP-|H3C[-_\s]|Comware-|3Com\s*OS|mpSSH_|FortiSSH_|PaloAltoNetworks[_-]|Zyxel\s*SSH|RGOS_SSH\b)|^(?:NetScreen|ROSSSH)\b").unwrap()
    });
    software == "-" || MATCH.is_match(software)
}

fn wrap(body: &str, limit: Duration) -> String {
    let seconds = limit.as_millis().div_ceil(1000).max(1);
    let command = WATCHDOG
        .trim()
        .replace("__NETCATTY_TIMEOUT__", &seconds.to_string())
        .replace("__NETCATTY_COMMAND__", body.trim());
    format!("exec sh -c {}", exec::quote_path(&command, false))
}

fn main_command(full: bool) -> String {
    let collect = |template: &str, processes: &str| {
        if full {
            template
                .trim()
                .replace("__NETCATTY_PROCESSES__", processes.trim())
                .replace("__NETCATTY_GPU__", GPU.trim())
        } else {
            template
                .trim()
                .replace("__NETCATTY_PROCESSES__; ", "")
                .replace("__NETCATTY_GPU__; ", "")
        }
    };
    let macos = collect(MACOS, PROCESSES_MACOS);
    let linux = collect(LINUX, PROCESSES_LINUX);
    wrap(
        &format!(
            r#"printf "NC_LATENCY_MARK|"; ostype=$(uname -s 2>/dev/null || echo "Unknown"); if [ "$ostype" = "Darwin" ]; then {macos}; elif [ "$ostype" = "Linux" ]; then {linux}; else echo "UNSUPPORTED_OS:$ostype"; fi"#
        ),
        SAMPLE_TIMEOUT,
    )
}

async fn capture(
    transport: &Transport,
    command: String,
    limit: Duration,
    stop: &CancellationToken,
) -> Result<exec::Captured, String> {
    if command.len() > EXEC_LIMIT {
        return Err(format!(
            "Server stats command exceeds Dropbear limit ({} bytes)",
            command.len()
        ));
    }
    exec::collect_bounded(transport, command, limit, 1024 * 1024, stop.cancelled())
        .await?
        .ok_or_else(|| "The metrics request was cancelled".into())
}

pub(super) fn current_gpu(transport: &Transport, sample: &Measurement) -> (Stats, u64) {
    let gpu = transport.metrics.gpu.lock().unwrap();
    let mut stats = sample.stats.clone();
    stats.gpu = gpu.stats.clone();
    (stats, gpu.at.max(sample.at))
}

fn schedule_gpu(transport: &Arc<Transport>, stop: &CancellationToken) {
    let cancellation = {
        let mut cache = transport.metrics.gpu.lock().unwrap();
        if cache.running.is_some() || cache.next.is_some_and(|next| next > Instant::now()) {
            return;
        }
        let cancellation = stop.child_token();
        cache.running = Some(cancellation.clone());
        cache.next = Some(Instant::now() + Duration::from_secs(10));
        cancellation
    };
    let transport = Arc::clone(transport);
    tauri::async_runtime::spawn(async move {
        let command = wrap(
            &format!(
                r#"if [ "$(uname -s 2>/dev/null)" = "Linux" ]; then {}; echo "GPU:$gpustat"; fi"#,
                GPU.trim()
            ),
            GPU_TIMEOUT,
        );
        let result = capture(&transport, command, GPU_TIMEOUT, &cancellation).await;
        let mut cache = transport.metrics.gpu.lock().unwrap();
        // A full terminal sample wins over a pending monitor-only GPU query.
        if !cancellation.is_cancelled()
            && let Ok(result) = result
        {
            let text = String::from_utf8_lossy(&result.stdout);
            let stats = parse_gpu(text.trim().strip_prefix("GPU:").unwrap_or_default());
            cache.publish(stats, now());
        }
        cache.running = None;
    });
}

pub(super) async fn sample(
    transport: &Arc<Transport>,
    full: bool,
    fresh_after: u64,
    stop: &CancellationToken,
) -> Result<Measurement, String> {
    if transport.single_channel || network_device(&transport.remote_software) {
        return Err("Server stats are not supported by this SSH server".into());
    }
    let mut sampler = tokio::select! {
        biased;
        _ = stop.cancelled() => return Err("The metrics request was cancelled".into()),
        state = transport.metrics.sample.lock() => state,
    };
    let candidate = if full { &sampler.full } else { &sampler.last };
    let freshness = if full { 4000 } else { 250 };
    if let Some(candidate) = candidate
        && candidate.at > fresh_after
        && now().saturating_sub(candidate.at) < freshness
    {
        if !full {
            schedule_gpu(transport, stop);
        }
        return Ok(candidate.clone());
    }
    if sampler.open_timed_out {
        return Err("Timed out opening the SSH command channel".into());
    }
    let attempt_ping = transport.ping_allowed && !sampler.ping_failed;
    let initial = async { capture(transport, main_command(full), SAMPLE_TIMEOUT, stop).await };
    let ping = async {
        if !attempt_ping {
            return None;
        }
        let start = Instant::now();
        let outcome = timeout(Duration::from_millis(700), transport.connection.send_ping()).await;
        if matches!(outcome, Ok(Ok(()))) && !transport.connection.is_closed() {
            return start.elapsed().as_millis().try_into().ok();
        }
        None
    };
    let (initial, latency_ms) = tokio::join!(initial, ping);
    sampler.ping_failed |= attempt_ping && latency_ms.is_none();
    let combined = async {
        let initial = initial?;
        let mut text = String::from_utf8_lossy(&initial.stdout).trim().to_owned();
        if text
            .trim_start_matches("NC_LATENCY_MARK|")
            .starts_with("CPURAW:")
        {
            let disk =
                capture(transport, wrap(DISKS, SAMPLE_TIMEOUT), SAMPLE_TIMEOUT, stop).await?;
            text.push('|');
            text.push_str(String::from_utf8_lossy(&disk.stdout).trim());
        }
        Ok::<_, String>((text, initial.response_latency_ms))
    }
    .await
    .inspect_err(|error| {
        sampler.open_timed_out |= error.contains("opening the SSH command channel");
    })?;
    let mut stats = sampler.baseline.sample(&combined.0)?;
    stats.latency_ms = latency_ms;
    stats.response_latency_ms = Some(combined.1);
    let at = now();
    if full {
        let mut cache = transport.metrics.gpu.lock().unwrap();
        if let Some(running) = &cache.running {
            running.cancel();
        }
        cache.publish(stats.gpu.clone(), at);
        cache.next = Some(Instant::now() + Duration::from_secs(10));
    } else {
        schedule_gpu(transport, stop);
        stats.gpu = transport.metrics.gpu.lock().unwrap().stats.clone();
    }
    let result = Measurement { stats, at };
    sampler.last = Some(result.clone());
    if full {
        sampler.full = Some(result.clone());
    }
    Ok(result)
}

fn failure(error: &str) -> Value {
    json!({ "success": false, "error": error })
}

#[tauri::command]
pub fn ssh_remote_info(window: WebviewWindow, session_id: &str) -> Value {
    let state = window.state::<SshSessions>();
    let Some(session) = state.get(window.label(), session_id) else {
        return failure("Session not found");
    };
    let transport = session.transport.get();
    json!({ "success": true,
        "remoteSshVersion": transport.map_or("", |transport| transport.remote_software.as_str()),
        "singleChannelSsh": transport.is_some_and(|transport| transport.single_channel),
    })
}

#[tauri::command]
pub async fn ssh_server_stats(window: WebviewWindow, session_id: String) -> Value {
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return failure(&error);
    }
    let state = window.state::<SshSessions>();
    let Some(session) = state.get(window.label(), &session_id) else {
        return failure("Session not found or not connected");
    };
    let Some(transport) = session.transport.get() else {
        return json!({ "success": false, "pending": true, "error": "SSH handshake in progress" });
    };
    let stop = CancellationToken::new();
    let mut closing = session.stop.subscribe();
    let request = sample(transport, true, 0, &stop);
    tokio::pin!(request);
    let measurement = tokio::select! {
        result = &mut request => result,
        _ = async { let _ = closing.wait_for(|stop| *stop).await; } => {
            stop.cancel();
            let _ = request.await;
            return failure("Session not found or not connected");
        },
    };
    match measurement {
        Ok(measurement) => json!({ "success": true, "stats": measurement.stats }),
        Err(error) => failure(&error),
    }
}

#[tauri::command]
pub async fn ssh_distro_info(window: WebviewWindow, session_id: String) -> Value {
    if let Err(error) = window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
    {
        return failure(&error);
    }
    let state = window.state::<SshSessions>();
    let Some(session) = state.get(window.label(), &session_id) else {
        return failure("Session not found or not connected");
    };
    let Some(transport) = session.transport.get() else {
        return failure("Session not found or not connected");
    };
    if transport.single_channel {
        return failure("This host does not support extra SSH channels");
    }
    let limit = Duration::from_secs(5);
    let command = wrap("cat /etc/os-release 2>/dev/null || uname -a", limit);
    let mut closing = session.stop.subscribe();
    let cancellation = async {
        let _ = closing.wait_for(|stop| *stop).await;
    };
    match exec::collect_bounded(transport, command, limit, 256 * 1024, cancellation).await {
        Ok(Some(output)) => json!({ "success": true,
            "stdout": String::from_utf8_lossy(&output.stdout), "stderr": String::from_utf8_lossy(&output.stderr),
        }),
        Ok(None) => failure("Session not found or not connected"),
        Err(error) => failure(&error),
    }
}
