mod probe;

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, State, WebviewWindow, ipc::Channel};
use tokio::sync::{Mutex as AsyncMutex, watch};
use tokio::time::sleep;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{
    SshOptions, SshSessions, TerminalEvent, Transport, authenticate, metrics, port_forward, route,
};
use metrics::{Measurement, now};
use probe::Probe;

const ENTRY_LIMIT: usize = 256;
const HISTORY_MILLIS: u64 = 30 * 60 * 1000;
const HISTORY_LIMIT: usize = 1800;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PanelDemand {
    id: String,
    run_id: String,
    interval: u64,
    hosts: Vec<HostDemand>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostDemand {
    id: String,
    kind: Option<String>,
    status: Option<String>,
    options: Option<SshOptions>,
    probe: Option<Probe>,
    #[serde(default)]
    companion_probes: Vec<Probe>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Cursor {
    runtime_id: String,
    epoch: u64,
    after: HashMap<String, Previous>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Previous {
    at: u64,
    stats_at: u64,
    history_id: String,
}

struct Panel {
    id: String,
    run_id: String,
    started_at: u64,
    interval: u64,
    hosts: Vec<Host>,
}

struct Host {
    id: String,
    key: Option<String>,
    status: &'static str,
    companions: Vec<Probe>,
}

enum Target {
    Ssh(port_forward::EndpointKey, Box<SshOptions>),
    Probe(Box<Probe>),
}

struct PreparedPanel {
    panel: Panel,
    targets: Vec<(String, Target)>,
}

async fn prepare(input: Vec<PanelDemand>) -> Vec<PreparedPanel> {
    let mut prepared = Vec::with_capacity(input.len());
    for panel in input {
        let mut hosts = Vec::with_capacity(panel.hosts.len());
        let mut targets = Vec::new();
        for request in panel.hosts {
            let target = if request.kind.as_deref() == Some("probe") {
                request
                    .probe
                    .filter(Probe::valid)
                    .map(|probe| (probe.key(), Target::Probe(Box::new(probe))))
            } else if let Some(mut options) = request.options
                && !options.hostname.trim().is_empty()
                && options
                    .extra
                    .get("singleChannelSsh")
                    .and_then(Value::as_bool)
                    != Some(true)
            {
                if options.username.trim().is_empty() {
                    options.username = "root".into();
                }
                let endpoint = port_forward::endpoint_key(
                    &options,
                    &route::fingerprint(options.proxy.as_ref(), &options.jump_hosts),
                )
                .await;
                Some((
                    URL_SAFE_NO_PAD.encode(endpoint),
                    Target::Ssh(endpoint, Box::new(options)),
                ))
            } else {
                None
            };
            let host = Host {
                id: request.id,
                key: target.as_ref().map(|(key, _)| key.clone()),
                status: match (request.status.as_deref(), target.is_some()) {
                    (_, true) => "limit",
                    (Some("login"), false) => "login",
                    (Some("error"), false) => "error",
                    _ => "unsupported",
                },
                companions: request
                    .companion_probes
                    .into_iter()
                    .filter(Probe::valid)
                    .collect(),
            };
            hosts.push(host);
            targets.extend(target);
        }
        prepared.push(PreparedPanel {
            panel: Panel {
                id: panel.id,
                run_id: panel.run_id,
                interval: panel.interval.clamp(1, 24 * 60 * 60),
                started_at: 0,
                hosts,
            },
            targets,
        });
    }
    prepared
}

#[derive(Clone, Eq, PartialEq)]
struct Schedule {
    interval: u64,
    fresh_after: u64,
    companions: Vec<Probe>,
}

struct Entry {
    id: String,
    history_id: String,
    probe: bool,
    owner: String,
    stop: CancellationToken,
    schedule: watch::Sender<Schedule>,
    live: Mutex<Live>,
}

struct Live {
    status: &'static str,
    transport: Weak<Transport>,
    measurement: Option<Measurement>,
    probe: Option<Value>,
    companions: HashMap<String, Value>,
    companion_at: u64,
    points: VecDeque<Value>,
}

impl Entry {
    fn status(&self, status: &'static str) {
        self.live.lock().unwrap().status = status;
    }

    fn view(&self, cursor: Option<&Previous>) -> Value {
        let live = self.live.lock().unwrap();
        let cursor = cursor.filter(|cursor| cursor.history_id == self.history_id);
        let history_cutoff = now().saturating_sub(HISTORY_MILLIS);
        let points: Vec<_> = live
            .points
            .iter()
            .filter(|point| {
                point["at"]
                    .as_u64()
                    .is_some_and(|at| at > history_cutoff && cursor.is_none_or(|last| at > last.at))
            })
            .collect();
        let mut result =
            json!({ "historyId": self.history_id, "status": live.status, "points": points });
        let (at, stats_at, stats) = if self.probe {
            let at = live
                .probe
                .as_ref()
                .and_then(|probe| probe["checkedAt"].as_u64())
                .unwrap_or(0);
            result["mode"] = json!("probe");
            if cursor.is_none_or(|last| last.stats_at != at) {
                result["probe"] = json!(live.probe);
            }
            (at, at, None)
        } else if let Some(sample) = &live.measurement {
            let (stats, gpu_at) = live.transport.upgrade().map_or_else(
                || (sample.stats.clone(), sample.at),
                |transport| metrics::current_gpu(&transport, sample),
            );
            (sample.at, gpu_at.max(live.companion_at), Some(stats))
        } else {
            (0, 0, None)
        };
        result["at"] = json!(at);
        result["statsAt"] = json!(stats_at);
        if !self.probe && cursor.is_none_or(|last| last.stats_at != stats_at) {
            result["stats"] = json!(stats);
            if !live.companions.is_empty() {
                result["companionProbes"] = json!(live.companions);
            }
        }
        result
    }
}

impl Live {
    fn point(&mut self, at: u64, point: Value) {
        self.points.push_back(point);
        while self.points.len() > HISTORY_LIMIT
            || self.points.front().is_some_and(|point| {
                point["at"]
                    .as_u64()
                    .is_some_and(|before| at.saturating_sub(before) > HISTORY_MILLIS)
            })
        {
            self.points.pop_front();
        }
    }
}

struct Runtime {
    runtime_id: String,
    epoch: u64,
    revisions: HashMap<String, u64>,
    retries: HashMap<String, HashSet<String>>,
    panels: HashMap<String, Vec<Panel>>,
    entries: HashMap<String, Arc<Entry>>,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            runtime_id: Uuid::new_v4().to_string(),
            epoch: 0,
            revisions: HashMap::new(),
            retries: HashMap::new(),
            panels: HashMap::new(),
            entries: HashMap::new(),
        }
    }
}

impl Runtime {
    fn schedule(&self) -> HashMap<String, Schedule> {
        let mut schedules = HashMap::<String, Schedule>::new();
        for panel in self.panels.values().flatten() {
            for host in &panel.hosts {
                let Some(key) = &host.key else { continue };
                let schedule = schedules.entry(key.clone()).or_insert_with(|| Schedule {
                    interval: panel.interval,
                    fresh_after: panel.started_at,
                    companions: Vec::new(),
                });
                schedule.interval = schedule.interval.min(panel.interval);
                schedule.fresh_after = schedule.fresh_after.max(panel.started_at);
                for probe in &host.companions {
                    if !schedule.companions.contains(probe) {
                        schedule.companions.push(probe.clone());
                    }
                }
            }
        }
        schedules
    }

    fn retime(&mut self, schedules: &HashMap<String, Schedule>, retry: &HashSet<String>) {
        self.entries.retain(|key, entry| {
            if let Some(schedule) = schedules.get(key)
                && !retry.contains(key)
            {
                entry.schedule.send_if_modified(|previous| {
                    if *previous == *schedule {
                        return false;
                    }
                    *previous = schedule.clone();
                    true
                });
                true
            } else {
                entry.stop.cancel();
                false
            }
        });
    }

    fn snapshot(&self, owner: &str, cursor: Option<&Cursor>) -> Value {
        let cursor = cursor
            .filter(|cursor| cursor.epoch == self.epoch && cursor.runtime_id == self.runtime_id);
        let own = self.panels.get(owner).map_or(&[][..], Vec::as_slice);
        let mut hosts = HashMap::new();
        let mut active = HashSet::new();
        let started: HashMap<_, _> = own
            .iter()
            .map(|panel| (&panel.id, panel.started_at))
            .collect();
        for host in own.iter().flat_map(|panel| &panel.hosts) {
            let entry = host.key.as_ref().and_then(|key| self.entries.get(key));
            let previous = cursor.and_then(|cursor| cursor.after.get(&host.id));
            let view = if let Some(entry) = entry {
                active.insert(&entry.id);
                entry.view(previous)
            } else {
                json!({ "historyId": "", "status": host.status, "at": 0, "statsAt": 0, "stats": null, "points": [] })
            };
            hosts.insert(&host.id, view);
        }
        json!({
            "historyMode": if cursor.is_some() { "append" } else { "replace" },
            "running": own.iter().map(|panel| &panel.id).collect::<Vec<_>>(),
            "count": self.panels.values().map(Vec::len).sum::<usize>(), "hostCount": self.entries.len(),
            "epoch": self.epoch, "runtimeId": self.runtime_id, "takenAt": now(), "activeSessions": active,
            "startedAt": started, "hosts": hosts,
        })
    }
}

#[derive(Default)]
pub struct Monitors {
    runtime: Mutex<Runtime>,
    authenticate: AsyncMutex<()>,
}

impl Monitors {
    pub fn stop_all(&self) {
        let mut runtime = self.runtime.lock().unwrap();
        runtime.epoch += 1;
        for revision in runtime.revisions.values_mut() {
            *revision += 1;
        }
        runtime.panels.clear();
        runtime.retries.clear();
        runtime.retime(&HashMap::new(), &HashSet::new());
    }

    pub fn remove_window(&self, owner: &str) {
        let mut runtime = self.runtime.lock().unwrap();
        *runtime.revisions.entry(owner.into()).or_default() += 1;
        runtime.panels.remove(owner);
        runtime.retries.remove(owner);
        let schedules = runtime.schedule();
        runtime.retime(&schedules, &HashSet::new());
    }
}

#[tauri::command]
pub async fn monitor_update(
    window: WebviewWindow,
    panels: Vec<PanelDemand>,
    output: Channel<TerminalEvent>,
) -> Value {
    let owner = window.label();
    let state = window.state::<Monitors>();
    let revision = {
        let mut runtime = state.runtime.lock().unwrap();
        let revision = runtime.revisions.entry(owner.into()).or_default();
        *revision += 1;
        *revision
    };
    let prepared = if window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_ok()
    {
        prepare(panels).await
    } else {
        Vec::new()
    };
    let mut runtime = state.runtime.lock().unwrap();
    if runtime.revisions.get(owner) != Some(&revision) {
        return runtime.snapshot(owner, None);
    }
    let previous = runtime.panels.remove(owner).unwrap_or_default();
    let (panels, targets): (Vec<_>, Vec<_>) = prepared
        .into_iter()
        .map(|prepared| {
            let mut panel = prepared.panel;
            panel.started_at = previous
                .iter()
                .find(|old| {
                    old.id == panel.id
                        && old.run_id == panel.run_id
                        && old.interval == panel.interval
                })
                .map_or_else(now, |old| old.started_at);
            (panel, prepared.targets)
        })
        .unzip();
    runtime.panels.insert(owner.into(), panels);
    let retries = runtime.retries.remove(owner).unwrap_or_default();
    let schedules = runtime.schedule();
    runtime.retime(&schedules, &retries);
    for (key, target) in targets.into_iter().flatten() {
        if runtime.entries.len() >= ENTRY_LIMIT || runtime.entries.contains_key(&key) {
            continue;
        }
        let entry = Arc::new(Entry {
            id: format!("monitor-{}", Uuid::new_v4()),
            history_id: Uuid::new_v4().to_string(),
            owner: owner.into(),
            probe: matches!(target, Target::Probe(_)),
            stop: CancellationToken::new(),
            schedule: watch::channel(schedules[&key].clone()).0,
            live: Mutex::new(Live {
                status: "queued",
                transport: Weak::new(),
                measurement: None,
                probe: None,
                companions: HashMap::new(),
                companion_at: 0,
                points: VecDeque::new(),
            }),
        });
        runtime.entries.insert(key, Arc::clone(&entry));
        tauri::async_runtime::spawn(run(entry, window.clone(), target, output.clone()));
    }
    runtime.snapshot(owner, None)
}

#[tauri::command]
pub fn monitor_snapshot(window: WebviewWindow, cursor: Option<Cursor>) -> Value {
    window
        .state::<Monitors>()
        .runtime
        .lock()
        .unwrap()
        .snapshot(window.label(), cursor.as_ref())
}

#[tauri::command]
pub fn monitor_stop_all(state: State<'_, Monitors>) {
    state.stop_all();
}

#[tauri::command]
pub fn monitor_retry(window: WebviewWindow, host_id: &str) {
    let state = window.state::<Monitors>();
    let mut runtime = state.runtime.lock().unwrap();
    let keys: Vec<_> = runtime
        .panels
        .get(window.label())
        .into_iter()
        .flatten()
        .flat_map(|panel| &panel.hosts)
        .filter(|host| host.id == host_id)
        .filter_map(|host| host.key.clone())
        .collect();
    runtime
        .retries
        .entry(window.label().into())
        .or_default()
        .extend(keys);
}

async fn run(
    entry: Arc<Entry>,
    window: WebviewWindow,
    target: Target,
    output: Channel<TerminalEvent>,
) {
    match target {
        Target::Ssh(endpoint, options) => run_ssh(entry, window, endpoint, *options, output).await,
        Target::Probe(probe) => run_probe(entry, window, *probe, output).await,
    }
}

async fn run_ssh(
    entry: Arc<Entry>,
    window: WebviewWindow,
    endpoint: port_forward::EndpointKey,
    mut options: SshOptions,
    output: Channel<TerminalEvent>,
) {
    options.session_id.clone_from(&entry.id);
    let start = async {
        let state = window.state::<Monitors>();
        let _serial = state.authenticate.lock().await;
        let terminal = window
            .state::<SshSessions>()
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|session| !*session.stop.borrow())
            .filter_map(|session| session.transport.get().cloned())
            .find(|transport| transport.endpoint == endpoint && !transport.connection.is_closed());
        if let Some(transport) = terminal.or_else(|| {
            window
                .state::<port_forward::PortForwards>()
                .reusable(&endpoint)
        }) {
            return Ok(transport);
        }
        entry.status("connecting");
        authenticate(window.clone(), options, output.clone(), "external").await
    };
    let transport = tokio::select! {
        biased;
        _ = entry.stop.cancelled() => {
            window.state::<SshSessions>().cancel_host_keys(&entry.owner, &entry.id);
            return;
        },
        result = start => match result {
            Ok(transport) => transport,
            Err(_) => { entry.status("login"); return; },
        },
    };
    if transport.single_channel || metrics::network_device(&transport.remote_software) {
        entry.status("unsupported");
        return;
    }
    entry.live.lock().unwrap().transport = Arc::downgrade(&transport);
    let mut schedule = entry.schedule.subscribe();
    let mut disconnected = transport.disconnected.clone();
    let mut failures = 0;
    let mut companion_task = None;
    loop {
        if entry.stop.is_cancelled() {
            break;
        }
        if transport.connection.is_closed() {
            entry.status("disconnected");
            break;
        }
        let current = schedule.borrow_and_update().clone();
        let sample = metrics::sample(&transport, false, current.fresh_after, &entry.stop).await;
        if entry.stop.is_cancelled() {
            break;
        }
        match sample {
            Ok(sample) => {
                failures = 0;
                let mut live = entry.live.lock().unwrap();
                live.status = "live";
                if live
                    .measurement
                    .as_ref()
                    .is_none_or(|before| before.at != sample.at)
                {
                    let stats = &sample.stats;
                    let memory = stats
                        .mem_used
                        .zip(stats.mem_total)
                        .filter(|(_, total)| *total > 0)
                        .map(|(used, total)| (used as f64 * 100.0 / total as f64).round());
                    live.point(sample.at, json!({ "at": sample.at, "cpu": stats.cpu, "memory": memory,
                        "disk": stats.disk_percent, "rx": stats.network_ready.then_some(stats.net_rx_speed),
                        "tx": stats.network_ready.then_some(stats.net_tx_speed), "latencyMs": stats.latency_ms,
                    }));
                    live.measurement = Some(sample);
                }
                let due = now().saturating_sub(live.companion_at)
                    >= current.interval.max(15).saturating_mul(1000);
                if current.companions.is_empty() {
                    if !live.companions.is_empty() {
                        live.companions.clear();
                        live.companion_at = now();
                    }
                } else if due
                    && companion_task
                        .as_ref()
                        .is_none_or(tokio::task::JoinHandle::is_finished)
                {
                    companion_task = Some(tokio::spawn(collect_companions(
                        Arc::clone(&entry),
                        window.clone(),
                        Arc::clone(&transport),
                        output.clone(),
                        current.companions.clone(),
                    )));
                }
            }
            Err(error)
                if error.contains("not supported") || error.contains("parse server stats") =>
            {
                entry.status("unsupported");
                break;
            }
            Err(_) => {
                failures += 1;
                entry.status("error");
            }
        }
        tokio::select! {
            _ = entry.stop.cancelled() => break,
            _ = disconnected.changed() => { entry.status("disconnected"); break; },
            _ = schedule.changed() => {},
            _ = sleep(Duration::from_secs(current.interval.saturating_mul(backoff(failures)))) => {},
        }
    }
    if let Some(task) = companion_task {
        task.abort();
    }
}

async fn collect_companions(
    entry: Arc<Entry>,
    window: WebviewWindow,
    transport: Arc<Transport>,
    output: Channel<TerminalEvent>,
    probes: Vec<Probe>,
) {
    let mut results = HashMap::new();
    for probe in probes {
        let result = probe
            .read(&window, &output, Some(&transport), &entry.stop)
            .await;
        if entry.stop.is_cancelled() {
            return;
        }
        results.insert(probe.protocol.clone(), result);
    }
    let mut live = entry.live.lock().unwrap();
    live.companion_at = now();
    live.companions = results;
}

async fn run_probe(
    entry: Arc<Entry>,
    window: WebviewWindow,
    probe: Probe,
    output: Channel<TerminalEvent>,
) {
    entry.status("connecting");
    let mut schedule = entry.schedule.subscribe();
    let mut failures = 0;
    loop {
        let interval = schedule.borrow_and_update().interval.max(5);
        let result = probe.read(&window, &output, None, &entry.stop).await;
        if entry.stop.is_cancelled() {
            break;
        }
        let reachable = result["reachable"].as_bool().unwrap_or(false);
        let at = result["checkedAt"].as_u64().unwrap_or_else(now);
        failures = if reachable { 0 } else { failures + 1 };
        {
            let mut live = entry.live.lock().unwrap();
            live.status = if reachable { "live" } else { "offline" };
            live.point(at, json!({ "at": at, "latencyMs": result["rttMs"], "cpu": null, "disk": null, "memory": null, "rx": null, "tx": null }));
            live.probe = Some(result);
        }
        tokio::select! {
            _ = entry.stop.cancelled() => break,
            _ = schedule.changed() => {},
            _ = sleep(Duration::from_secs(interval.saturating_mul(backoff(failures)))) => {},
        }
    }
}

fn backoff(failures: u32) -> u64 {
    (1 << failures.min(3)).min(6)
}
