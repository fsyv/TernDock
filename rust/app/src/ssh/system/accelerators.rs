mod ascend;

use std::{collections::HashMap, sync::LazyLock, time::Duration};

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use super::{MIB, Target, sh};

const NVIDIA_DEVICES: &str = "--query-gpu=index,uuid,name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,power.limit,fan.speed,driver_version";
const NVIDIA_PROCESSES: &str = "--query-compute-apps=gpu_uuid,pid,process_name,used_gpu_memory";

const POSIX: &str = r#"
if command -v nvidia-smi >/dev/null 2>&1; then
    printf '%s\n' '__NC_NVIDIA_DEVICES__'
    nvidia-smi '{devices}' --format=csv,noheader,nounits 2>/dev/null || true
    printf '%s\n' '__NC_NVIDIA_PROCESSES__'
    nvidia-smi '{processes}' --format=csv,noheader,nounits 2>/dev/null || true
fi
if command -v npu-smi >/dev/null 2>&1; then
    ids=$(npu-smi info -l 2>/dev/null | sed -n 's/^[[:space:]]*NPU ID[[:space:]]*:[[:space:]]*\([0-9][0-9]*\).*/\1/p')
    if [ -z "$ids" ]; then
        ids=$(npu-smi info -m 2>/dev/null | awk 'NR>1 && $1 ~ /^[0-9]+$/ {print $1}')
    fi
    for id in $(printf '%s\n' "$ids" | sort -nu); do
        printf '%s\n' "__NC_NPU_DEVICE__=$id"
        for query in board common usages memory; do
            npu-smi info -t "$query" -i "$id" 2>/dev/null || true
        done
    done
    printf '%s\n' '__NC_NPU_INFO__'
    npu-smi info 2>/dev/null || true
    printf '%s\n' '__NC_NPU_PROCS__'
    npu-smi info -t proc-mem 2>/dev/null || true
fi
printf '%s\n' '__NC_ACCEL_END__'
"#;

#[derive(Clone, Copy, Default, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "lowercase")]
enum Vendor {
    #[default]
    Ascend,
    Nvidia,
}

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Device {
    vendor: Vendor,
    index: u32,
    uuid: String,
    name: String,
    utilization_percent: Option<f64>,
    memory_used_mb: Option<f64>,
    memory_total_mb: Option<f64>,
    temperature_c: Option<f64>,
    power_draw_w: Option<f64>,
    power_limit_w: Option<f64>,
    fan_percent: Option<f64>,
    driver_version: Option<String>,
    health: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Process {
    vendor: Vendor,
    gpu_index: u32,
    pid: u64,
    process_name: String,
    memory_used_mb: Option<f64>,
}

fn number(text: &str) -> Option<f64> {
    static NUMBER: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[+-]?(?:[0-9]+(?:\.[0-9]*)?|\.[0-9]+)(?:[eE][+-]?[0-9]+)?").unwrap()
    });
    let stripped = text.trim().replace([',', '%'], "");
    NUMBER
        .find(&stripped)?
        .as_str()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
}

fn nvidia_devices(rows: &[&str]) -> Vec<Device> {
    rows.iter()
        .filter_map(|line| {
            let fields: Vec<_> = line.split(',').map(str::trim).collect();
            let [index, uuid, name, ..] = fields.as_slice() else {
                return None;
            };
            let index = index.parse().ok()?;
            let metric = |index| fields.get(index).and_then(|field: &&str| number(field));
            Some(Device {
                vendor: Vendor::Nvidia,
                index,
                uuid: (*uuid).into(),
                name: if name.is_empty() {
                    format!("GPU {index}")
                } else {
                    (*name).into()
                },
                utilization_percent: metric(3),
                memory_used_mb: metric(4),
                memory_total_mb: metric(5),
                temperature_c: metric(6),
                power_draw_w: metric(7),
                power_limit_w: metric(8),
                fan_percent: metric(9),
                driver_version: fields
                    .get(10)
                    .filter(|version| !version.is_empty())
                    .map(|version| (*version).into()),
                health: None,
            })
        })
        .collect()
}

fn nvidia_processes(rows: &[&str], devices: &[Device]) -> Vec<Process> {
    let by_uuid: HashMap<_, _> = devices
        .iter()
        .filter(|device| !device.uuid.is_empty())
        .map(|device| (device.uuid.as_str(), device.index))
        .collect();
    rows.iter()
        .filter_map(|line| {
            let mut fields = line.split(',').map(str::trim);
            let uuid = fields.next()?;
            let pid = fields.next()?.parse().ok().filter(|pid| *pid > 0)?;
            let process_name = fields.next()?.into();
            Some(Process {
                vendor: Vendor::Nvidia,
                gpu_index: by_uuid.get(uuid).copied().unwrap_or_default(),
                pid,
                process_name,
                memory_used_mb: fields.next().and_then(number),
            })
        })
        .collect()
}

#[derive(Default)]
enum Section {
    #[default]
    Ignore,
    NvidiaDevices,
    NvidiaProcesses,
    NpuDevice(usize),
    NpuInfo,
    NpuProcesses,
}

fn snapshot(stdout: &str) -> Value {
    let (mut gpu, mut gpu_procs, mut npu, mut npu_info, mut npu_procs) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut section = Section::default();
    for line in stdout.lines().map(str::trim) {
        section = match line {
            "__NC_NVIDIA_DEVICES__" => Section::NvidiaDevices,
            "__NC_NVIDIA_PROCESSES__" => Section::NvidiaProcesses,
            "__NC_NPU_INFO__" => Section::NpuInfo,
            "__NC_NPU_PROCS__" => Section::NpuProcesses,
            marker if marker.starts_with("__NC_NPU_DEVICE__=") => {
                match marker["__NC_NPU_DEVICE__=".len()..].parse() {
                    Ok(index) => {
                        npu.push((index, Vec::new()));
                        Section::NpuDevice(npu.len() - 1)
                    }
                    Err(_) => Section::Ignore,
                }
            }
            marker if marker.starts_with("__NC_") => Section::Ignore,
            _ => {
                match section {
                    Section::NvidiaDevices => gpu.push(line),
                    Section::NvidiaProcesses => gpu_procs.push(line),
                    Section::NpuDevice(index) => npu[index].1.push(line),
                    Section::NpuInfo => npu_info.push(line),
                    Section::NpuProcesses => npu_procs.push(line),
                    Section::Ignore => {}
                }
                continue;
            }
        };
    }
    let mut devices = nvidia_devices(&gpu);
    let mut processes = nvidia_processes(&gpu_procs, &devices);
    let nvidia_driver_version = devices
        .iter()
        .find_map(|device| device.driver_version.clone());
    devices.extend(ascend::devices(npu, &npu_info));
    processes.extend(ascend::processes(&npu_procs, &npu_info));
    devices.sort_by_key(|device| (device.vendor, device.index));
    json!({
        "success": true,
        "devices": devices,
        "processes": processes,
        "nvidiaDriverVersion": nvidia_driver_version,
        "probedAt": chrono::Utc::now().timestamp_millis(),
    })
}

pub(super) async fn list(target: &Target) -> Result<Value, String> {
    if target.is_windows() {
        return list_windows(target).await;
    }
    let collect = POSIX
        .replace("{devices}", NVIDIA_DEVICES)
        .replace("{processes}", NVIDIA_PROCESSES);
    let output = target.run(sh(&collect), 15, MIB, None).await?;
    if !output.succeeded() {
        return Err(output.error("Failed to query accelerators"));
    }
    Ok(snapshot(&output.stdout))
}

async fn collect_windows(target: &Target, binary: &str, arguments: &[&str]) -> String {
    let args: Vec<_> = arguments
        .iter()
        .map(|argument| (*argument).into())
        .collect();
    target
        .run_cli(binary, &args, 15, None)
        .await
        .ok()
        .filter(|result| result.succeeded())
        .map(|result| result.stdout)
        .unwrap_or_default()
}

async fn list_windows(target: &Target) -> Result<Value, String> {
    let threads = async {
        tokio::join!(
            collect_windows(
                target,
                "nvidia-smi",
                &[NVIDIA_DEVICES, "--format=csv,noheader,nounits"]
            ),
            collect_windows(
                target,
                "nvidia-smi",
                &[NVIDIA_PROCESSES, "--format=csv,noheader,nounits"]
            ),
            collect_windows(target, "npu-smi", &["info"]),
            collect_windows(target, "npu-smi", &["info", "-t", "proc-mem"]),
        )
    };
    let (gpu, gpu_procs, npu, npu_procs) = tokio::time::timeout(Duration::from_secs(15), threads)
        .await
        .map_err(|_| "Local accelerator query timed out")?;
    let text = format!(
        "__NC_NVIDIA_DEVICES__\n{gpu}\n__NC_NVIDIA_PROCESSES__\n{gpu_procs}\n__NC_NPU_INFO__\n{npu}\n__NC_NPU_PROCS__\n{npu_procs}"
    );
    Ok(snapshot(&text))
}
