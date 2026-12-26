use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Instant;

use regex::Regex;
use serde::Serialize;

#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::ssh) struct Stats {
    pub cpu: Option<u64>,
    cpu_cores: Option<u64>,
    cpu_per_core: Vec<u64>,
    #[serde(flatten)]
    pub gpu: GpuStats,
    pub mem_total: Option<u64>,
    pub mem_used: Option<u64>,
    mem_free: Option<u64>,
    mem_buffers: Option<u64>,
    mem_cached: Option<u64>,
    swap_total: Option<u64>,
    swap_used: Option<u64>,
    top_processes: Vec<Process>,
    pub disk_percent: Option<u64>,
    disk_used: Option<f64>,
    disk_total: Option<f64>,
    disks: Vec<Disk>,
    disk_read_speed: Option<f64>,
    disk_write_speed: Option<f64>,
    fd_used: Option<u64>,
    fd_max: Option<u64>,
    pub network_ready: bool,
    pub net_rx_speed: u64,
    pub net_tx_speed: u64,
    pub latency_ms: Option<u64>,
    pub response_latency_ms: Option<u64>,
    net_interfaces: Vec<NetworkInterface>,
    hostname: String,
    os_name: String,
    kernel_release: String,
    uptime_seconds: Option<f64>,
    load_average: Vec<f64>,
}

#[derive(Clone, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(in crate::ssh) struct GpuStats {
    gpu: Option<u64>,
    gpu_name: Option<String>,
    gpu_mem_used: Option<u64>,
    gpu_mem_total: Option<u64>,
    gpus: Vec<Gpu>,
}

#[derive(Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
struct Gpu {
    index: u64,
    name: String,
    utilization: Option<u64>,
    memory_used: Option<u64>,
    memory_total: Option<u64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    pid: String,
    mem_percent: f64,
    command: String,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Disk {
    mount_point: String,
    used: f64,
    total: f64,
    percent: u64,
    #[serde(skip_serializing_if = "str::is_empty")]
    capacity_key: String,
    #[serde(skip_serializing_if = "str::is_empty")]
    filesystem_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_read_speed: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    disk_write_speed: Option<f64>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct NetworkInterface {
    name: String,
    rx_bytes: u64,
    tx_bytes: u64,
    rx_speed: u64,
    tx_speed: u64,
}

#[derive(Default)]
pub(super) struct Baseline {
    cpu: Option<(u64, u64)>,
    cores: Vec<(u64, u64)>,
    network: HashMap<String, (u64, u64)>,
    network_at: Option<Instant>,
    physical: Option<BlockSample>,
    partitions: Option<BlockSample>,
}

struct BlockSample {
    uptime: f64,
    devices: HashMap<String, (u64, u64)>,
}

fn parse_number(value: &str) -> Option<u64> {
    value.trim().parse().ok()
}

fn finite(value: &str) -> Option<f64> {
    let number: f64 = value.trim().parse().ok()?;
    (number.is_finite() && number >= 0.0).then_some(number)
}

fn cpu_usage(current: (u64, u64), previous: (u64, u64)) -> Option<u64> {
    let total = current.0.checked_sub(previous.0)?;
    let idle = current.1.checked_sub(previous.1)?;
    (total > 0).then(|| ((total.saturating_sub(idle) as f64 * 100.0) / total as f64).round() as u64)
}

fn parse_disk(entry: &str) -> Option<Disk> {
    let mut values = entry.splitn(5, ':');
    let mount_point = values.next()?;
    let used = finite(values.next()?)?;
    let total = finite(values.next()?).filter(|total| *total > 0.0)?;
    let percent =
        parse_number(values.next()?).unwrap_or_else(|| (used * 100.0 / total).round() as u64);
    let metadata = values.next().unwrap_or_default().trim();
    let (filesystem_type, capacity_key) = metadata
        .strip_prefix("fs=")
        .and_then(|text| text.split_once(':'))
        .unwrap_or(("", metadata));
    Some(Disk {
        mount_point: mount_point.into(),
        used,
        total,
        percent,
        capacity_key: capacity_key.into(),
        filesystem_type: filesystem_type.into(),
        disk_read_speed: None,
        disk_write_speed: None,
    })
}

fn block_sample(value: &str) -> Option<BlockSample> {
    let (uptime, counters) = value.trim().split_once(';')?;
    let uptime = finite(uptime)?;
    let mut devices = HashMap::new();
    for record in counters.trim_end_matches(',').split(',') {
        let (device, ticks) = record.split_once(':')?;
        let (read, write) = ticks.split_once(':')?;
        if device.is_empty()
            || !device
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || b"_.!-".contains(&ch))
        {
            return None;
        }
        if devices
            .insert(device.into(), (parse_number(read)?, parse_number(write)?))
            .is_some()
        {
            return None;
        }
    }
    Some(BlockSample { uptime, devices })
}

fn block_rates(
    current: &BlockSample,
    previous: &BlockSample,
    device: Option<&str>,
) -> Option<(f64, f64)> {
    let seconds = current.uptime - previous.uptime;
    if seconds <= 0.0 {
        return None;
    }
    if let Some(device) = device {
        let now = current.devices.get(device)?;
        let then = previous.devices.get(device)?;
        return Some((
            now.0.checked_sub(then.0)? as f64 * 512.0 / seconds,
            now.1.checked_sub(then.1)? as f64 * 512.0 / seconds,
        ));
    }
    if current.devices.len() != previous.devices.len() {
        return None;
    }
    current
        .devices
        .iter()
        .try_fold((0.0, 0.0), |(read, write), (name, now)| {
            let then = previous.devices.get(name)?;
            Some((
                read + now.0.checked_sub(then.0)? as f64 * 512.0 / seconds,
                write + now.1.checked_sub(then.1)? as f64 * 512.0 / seconds,
            ))
        })
}

fn mounted_devices(input: &str) -> HashMap<String, &str> {
    static ESCAPE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\\([0-7]{3})").unwrap());
    input
        .split(',')
        .filter_map(|record| {
            let (mount, device) = record.rsplit_once(':')?;
            let mount = ESCAPE.replace_all(mount, |captures: &regex::Captures<'_>| {
                u32::from_str_radix(&captures[1], 8)
                    .ok()
                    .and_then(char::from_u32)
                    .unwrap_or('\u{fffd}')
                    .to_string()
            });
            Some((mount.into_owned(), device))
        })
        .collect()
}

pub(super) fn parse_gpu(input: &str) -> GpuStats {
    let mut records = input.trim().split(" ;; ");
    let head = records.next().unwrap_or_default();
    let mut fields = head.split_whitespace();
    let Some(gpu) = fields.next().and_then(parse_number) else {
        return GpuStats::default();
    };
    let gpu_mem_used = fields.next().and_then(parse_number);
    let gpu_mem_total = fields.next().and_then(parse_number);
    let name = fields.collect::<Vec<_>>().join(" ");
    let gpus = records
        .filter_map(|record| {
            let fields: Vec<_> = record.split('\t').collect();
            let [index, name @ .., utilization, memory_used, memory_total] = fields.as_slice()
            else {
                return None;
            };
            if name.is_empty() {
                return None;
            }
            Some(Gpu {
                index: parse_number(index)?,
                name: name.join("\t").trim().to_owned(),
                utilization: parse_number(utilization).map(|value| value.min(100)),
                memory_used: parse_number(memory_used),
                memory_total: parse_number(memory_total),
            })
        })
        .collect();
    GpuStats {
        gpu: Some(gpu.min(100)),
        gpu_name: (!name.is_empty()).then_some(name),
        gpu_mem_used,
        gpu_mem_total,
        gpus,
    }
}

impl Baseline {
    pub(super) fn sample(&mut self, output: &str) -> Result<Stats, String> {
        let fields: HashMap<_, _> = output
            .trim()
            .split('|')
            .filter_map(|part| part.split_once(':'))
            .map(|(key, value)| (key.trim(), value.trim()))
            .collect();
        let get = |key| fields.get(key).copied().unwrap_or_default();
        if let Some(os) = fields.get("UNSUPPORTED_OS") {
            return Err(format!("Server stats not supported on this OS ({os})"));
        }
        let mut stats = Stats {
            cpu_cores: parse_number(get("CORES")).filter(|cores| *cores > 0),
            hostname: get("HOST").into(),
            os_name: get("OS").into(),
            kernel_release: get("KERNEL").into(),
            uptime_seconds: finite(get("UPTIME")),
            load_average: get("LOAD")
                .split_whitespace()
                .filter_map(finite)
                .take(3)
                .collect(),
            gpu: parse_gpu(get("GPU")),
            ..Stats::default()
        };
        // Linux file-nr reports allocated, unused and maximum file handles.
        // Omit the indicator when procfs is unavailable or the sample is incomplete.
        let mut counters = get("FD").split_whitespace();
        let mut fd = || counters.next().and_then(parse_number);
        if let (Some(allocated), Some(unused), Some(max)) = (fd(), fd(), fd())
            && max > 0
            && let Some(used) = allocated.checked_sub(unused)
        {
            stats.fd_used = Some(used);
            stats.fd_max = Some(max);
        }
        let cpu = {
            let mut cpu = get("CPURAW").split_whitespace().filter_map(parse_number);
            cpu.next().zip(cpu.next())
        };
        let cores: Vec<_> = get("PERCORERAW")
            .split(',')
            .filter_map(|entry| {
                let (total, idle) = entry.split_once(':')?;
                Some((parse_number(total)?, parse_number(idle)?))
            })
            .collect();
        stats.cpu = cpu
            .zip(self.cpu)
            .and_then(|(now, before)| cpu_usage(now, before))
            .or_else(|| finite(get("CPU")).map(|cpu| cpu.round().min(100.0) as u64));
        stats.cpu_per_core = cores
            .iter()
            .enumerate()
            .map(|(index, now)| {
                self.cores
                    .get(index)
                    .and_then(|before| cpu_usage(*now, *before))
                    .unwrap_or(0)
            })
            .collect();

        let mut mem = get("MEMINFO").split_whitespace().map(parse_number);
        [
            stats.mem_total,
            stats.mem_free,
            stats.mem_buffers,
            stats.mem_cached,
            stats.swap_total,
        ] = std::array::from_fn(|_| mem.next().flatten());
        stats.mem_used = stats
            .mem_total
            .zip(stats.mem_free)
            .zip(stats.mem_buffers)
            .zip(stats.mem_cached)
            .map(|(((total, free), buffers), cached)| {
                total
                    .saturating_sub(free)
                    .saturating_sub(buffers)
                    .saturating_sub(cached)
            });
        stats.swap_used = stats
            .swap_total
            .zip(mem.next().flatten())
            .map(|(total, free)| total.saturating_sub(free));
        if stats.cpu.is_none() && stats.mem_total.is_none() && stats.cpu_cores.is_none() {
            return Err("Unable to parse server stats (unsupported OS or shell)".into());
        }
        self.cpu = cpu;
        self.cores = cores;
        stats.top_processes = get("PROCS")
            .split(',')
            .filter_map(|process| {
                let mut parts = process.splitn(3, ';');
                Some(Process {
                    pid: parts.next()?.into(),
                    mem_percent: finite(parts.next()?)?,
                    command: parts.next()?.into(),
                })
            })
            .collect();
        let physical = block_sample(get("DISKIO"));
        if let Some((read, write)) = physical
            .as_ref()
            .zip(self.physical.as_ref())
            .and_then(|(now, before)| block_rates(now, before, None))
        {
            stats.disk_read_speed = Some(read);
            stats.disk_write_speed = Some(write);
        }
        self.physical = physical;
        let partitions = block_sample(get("PARTITIONIO"));
        let mounts = mounted_devices(get("DISKMOUNTS"));
        stats.disks = get("DISKS")
            .split(',')
            .filter_map(parse_disk)
            .map(|mut disk| {
                if let Some((read, write)) = partitions
                    .as_ref()
                    .zip(self.partitions.as_ref())
                    .zip(mounts.get(&disk.mount_point))
                    .and_then(|((now, before), device)| block_rates(now, before, Some(device)))
                {
                    disk.disk_read_speed = Some(read);
                    disk.disk_write_speed = Some(write);
                }
                disk
            })
            .collect();
        self.partitions = partitions;
        if let Some(root) = stats.disks.iter().find(|disk| disk.mount_point == "/") {
            stats.disk_percent = Some(root.percent);
            stats.disk_used = Some(root.used);
            stats.disk_total = Some(root.total);
        }

        let now = Instant::now();
        let seconds = self
            .network_at
            .map_or(0.0, |then| now.duration_since(then).as_secs_f64());
        stats.network_ready = seconds > 0.0 && !self.network.is_empty();
        let mut network = HashMap::new();
        for record in get("NET").split(',') {
            let mut parts = record.splitn(3, ':');
            let Some(((name, rx_bytes), tx_bytes)) = parts
                .next()
                .zip(parts.next().and_then(parse_number))
                .zip(parts.next().and_then(parse_number))
            else {
                continue;
            };
            let (rx_speed, tx_speed) = match self.network.get(name) {
                Some(&(rx, tx)) if seconds > 0.0 => (
                    (rx_bytes.saturating_sub(rx) as f64 / seconds).round() as u64,
                    (tx_bytes.saturating_sub(tx) as f64 / seconds).round() as u64,
                ),
                _ => (0, 0),
            };
            network.insert(name.into(), (rx_bytes, tx_bytes));
            stats.net_rx_speed = stats.net_rx_speed.saturating_add(rx_speed);
            stats.net_tx_speed = stats.net_tx_speed.saturating_add(tx_speed);
            stats.net_interfaces.push(NetworkInterface {
                name: name.into(),
                rx_bytes,
                tx_bytes,
                rx_speed,
                tx_speed,
            });
        }
        self.network = network;
        self.network_at = Some(now);
        Ok(stats)
    }
}
