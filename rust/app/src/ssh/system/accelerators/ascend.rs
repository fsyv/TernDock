use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;

use super::{Device, Process, Vendor, number};

fn driver_version(lines: &[&str]) -> Option<String> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)\|\s*npu-smi\s+\S+\s+.*?Version:\s*([^|\s]+)").unwrap());
    lines.iter().find_map(|line| {
        let matched = VERSION.captures(line)?;
        Some(matched[1].into())
    })
}

fn typed_device(index: u32, lines: &[&str]) -> Device {
    static HBM_PAIR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"(?i)HBM.*?(?:(?:Memory|Usage)\(|Used Memory).*?(\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)",
        )
        .unwrap()
    });
    static TEXT_PADDING: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s{2,}").unwrap());
    let values: Vec<_> = lines
        .iter()
        .filter_map(|line| line.split_once([':', '=']))
        .map(|(key, value)| (key.trim().to_ascii_lowercase(), value.trim()))
        .collect();
    let field = |labels: &[&str]| {
        labels.iter().find_map(|label| {
            values.iter().find_map(|(key, value)| {
                (key.ends_with(label) && !value.is_empty()).then_some(*value)
            })
        })
    };
    let metric = |labels: &[&str]| field(labels).and_then(number);
    let text = |labels: &[&str]| {
        field(labels).and_then(|value| {
            let leading = TEXT_PADDING.splitn(value, 2).next()?.trim();
            (!leading.is_empty()).then(|| leading.to_owned())
        })
    };
    let pair = lines.iter().find_map(|line| HBM_PAIR.captures(line));
    let memory_total_mb = pair.as_ref().and_then(|pair| number(&pair[2])).or_else(|| {
        metric(&[
            "hbm total memory(mb)",
            "hbm capacity(mb)",
            "total hbm memory(mb)",
            "total hbm memory",
        ])
    });
    let memory_used_mb = pair
        .as_ref()
        .and_then(|pair| number(&pair[1]))
        .or_else(|| {
            metric(&[
                "hbm used memory(mb)",
                "hbm memory usage(mb)",
                "used hbm memory(mb)",
                "used hbm memory",
            ])
        })
        .or_else(|| {
            let total = memory_total_mb.filter(|total| *total > 0.0)?;
            let rate = metric(&["hbm usage rate(%)", "hbm usage rate"])?;
            Some(rate / 100.0 * total)
        });
    Device {
        index,
        name: text(&[
            "product name",
            "npu name",
            "chip name",
            "model",
            "board name",
        ])
        .unwrap_or_else(|| format!("Ascend NPU {index}")),
        utilization_percent: metric(&[
            "aicore usage rate(%)",
            "aicore usage rate",
            "ai core usage",
        ]),
        memory_used_mb,
        memory_total_mb,
        temperature_c: metric(&["temperature(c)", "temp(c)", "temperature"]),
        power_draw_w: metric(&[
            "npu real-time power(w)",
            "power dissipation(w)",
            "power(w)",
            "power",
        ]),
        health: text(&["health", "health status"]),
        ..Default::default()
    }
}

fn max_metric(metric: &mut Option<f64>, value: Option<f64>) {
    if let Some(next) = value {
        *metric = Some(metric.map_or(next, |previous| previous.max(next)));
    }
}

enum TableRow<'a> {
    Summary {
        index: u32,
        name: &'a str,
        health: &'a str,
        power: Option<f64>,
        temperature: Option<f64>,
    },
    Chip {
        npu: Option<u32>,
        utilization: Option<f64>,
        hbm: Option<(f64, f64)>,
    },
}

fn table_row(line: &str, adjacent_to_summary: bool) -> Option<TableRow<'_>> {
    static SUMMARY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\|\s*(\d+)\s+(\S+)\s+\|\s*(\S+)\s+\|\s*(\S+)\s+(\d+(?:\.\d+)?)\b").unwrap()
    });
    static BUS_CHIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\|\s*\d+\s*\d*\s*\|\s*(?:[0-9A-Fa-f:.]+|NA)\s*\|\s*(\d+(?:\.\d+)?)\b")
            .unwrap()
    });
    static LEGACY_CHIP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^\|\s*(\d+)\s+\d+\s+\d+\s+(\d+(?:\.\d+)?)\s+\d+(?:\.\d+)?\s*/\s*\d+(?:\.\d+)?\s+(\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)").unwrap()
    });
    static PAIR: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(\d+(?:\.\d+)?)\s*/\s*(\d+(?:\.\d+)?)").unwrap());
    if !line.starts_with('|') {
        return None;
    }
    let bus_chip = BUS_CHIP.captures(line);
    // Two numeric chip columns can match the summary grammar on multichip cards.
    if let Some(row) = SUMMARY
        .captures(line)
        .filter(|_| !adjacent_to_summary || bus_chip.is_none())
    {
        let name = row.get(2)?.as_str();
        if ["npu", "chip", "name"]
            .iter()
            .any(|word| name.eq_ignore_ascii_case(word))
        {
            return None;
        }
        return Some(TableRow::Summary {
            index: row[1].parse().ok()?,
            name,
            health: row.get(3)?.as_str(),
            power: number(&row[4]),
            temperature: number(&row[5]),
        });
    }
    if let Some(row) = LEGACY_CHIP.captures(line) {
        return Some(TableRow::Chip {
            npu: row[1].parse().ok(),
            utilization: number(&row[2]),
            hbm: number(&row[3]).zip(number(&row[4])),
        });
    }
    let row = bus_chip?;
    let hbm = PAIR
        .captures_iter(line)
        .last()
        .and_then(|pair| number(&pair[1]).zip(number(&pair[2])));
    Some(TableRow::Chip {
        npu: None,
        utilization: number(&row[1]),
        hbm,
    })
}

fn table_devices(lines: &[&str]) -> Vec<Device> {
    let mut devices: Vec<Device> = Vec::new();
    let mut last = None;
    let mut summary_on_previous_line = false;
    for line in lines {
        let adjacent_to_summary = std::mem::take(&mut summary_on_previous_line);
        match table_row(line, adjacent_to_summary) {
            Some(TableRow::Summary {
                index,
                name,
                health,
                power,
                temperature,
            }) => {
                let row = devices
                    .iter()
                    .position(|device| device.index == index)
                    .unwrap_or_else(|| {
                        devices.push(Device {
                            index,
                            name: name.into(),
                            ..Default::default()
                        });
                        devices.len() - 1
                    });
                let device = &mut devices[row];
                max_metric(&mut device.temperature_c, temperature);
                device.power_draw_w = device.power_draw_w.or(power);
                if device
                    .health
                    .as_deref()
                    .is_none_or(|value| value.eq_ignore_ascii_case("ok"))
                {
                    device.health = Some(health.into());
                }
                last = Some(row);
                summary_on_previous_line = true;
            }
            Some(TableRow::Chip {
                npu,
                utilization,
                hbm,
            }) => {
                let row = npu
                    .filter(|_| !adjacent_to_summary)
                    .and_then(|id| devices.iter().position(|device| device.index == id))
                    .or(last);
                if let Some(device) = row.and_then(|index| devices.get_mut(index)) {
                    max_metric(&mut device.utilization_percent, utilization);
                    if let Some((used, total)) = hbm {
                        device.memory_used_mb =
                            Some(device.memory_used_mb.unwrap_or_default() + used);
                        device.memory_total_mb =
                            Some(device.memory_total_mb.unwrap_or_default() + total);
                    }
                }
            }
            None => {}
        }
    }
    devices
}

pub(super) fn devices(typed: Vec<(u32, Vec<&str>)>, info: &[&str]) -> Vec<Device> {
    let mut result: Vec<_> = typed
        .into_iter()
        .map(|(index, lines)| typed_device(index, &lines))
        .collect();
    let mut by_id: HashMap<_, _> = result
        .iter()
        .enumerate()
        .map(|(offset, device)| (device.index, offset))
        .collect();
    for table in table_devices(info) {
        if let Some(&offset) = by_id.get(&table.index) {
            let device = &mut result[offset];
            if device.name == format!("Ascend NPU {}", device.index) {
                device.name = table.name;
            }
            device.utilization_percent = device.utilization_percent.or(table.utilization_percent);
            device.memory_used_mb = device.memory_used_mb.or(table.memory_used_mb);
            device.memory_total_mb = device.memory_total_mb.or(table.memory_total_mb);
            device.temperature_c = device.temperature_c.or(table.temperature_c);
            device.power_draw_w = device.power_draw_w.or(table.power_draw_w);
            device.health = device.health.take().or(table.health);
        } else {
            by_id.insert(table.index, result.len());
            result.push(table);
        }
    }
    let version = driver_version(info);
    for device in &mut result {
        device.driver_version.clone_from(&version);
    }
    result
}

pub(super) fn processes(proc_mem: &[&str], info: &[&str]) -> Vec<Process> {
    static FORMATS: LazyLock<[Regex; 4]> = LazyLock::new(|| {
        [
        r"(?i)(?:NPU|Device)?\s*I?D?\s*[:=]?\s*(\d+).*?\bPID\s*[:=]?\s*(\d+).*?\b(?:Name|Process)\s*[:=]?\s*(\S+).*?(?:Memory|Mem)\s*[:=]?\s*(\d+(?:\.\d+)?)",
        r"^\|\s*(\d+)\s+\d+\s+\|\s+(\d+)\s+\|\s*([^|]+?)\s*\|\s*(\d+(?:\.\d+)?)",
        r"^\|\s*(\d+)\s*\|\s*\d+\s*\|\s*(\d+)\s*\|\s*([^|]+?)\s*\|\s*(\d+(?:\.\d+)?)",
        r"^\|\s*(\d+)\s+\d+\s+(\d+)\s+(\S+)\s+(\d+(?:\.\d+)?)\s*\|?\s*$",
    ].map(|format| Regex::new(format).unwrap())
    });
    let mut seen = HashSet::new();
    proc_mem
        .iter()
        .chain(info)
        .filter_map(|line| {
            let matched = FORMATS.iter().find_map(|format| format.captures(line))?;
            let gpu_index = matched[1].parse().ok()?;
            let pid = matched[2].parse().ok().filter(|pid| *pid > 0)?;
            let name = matched.get(3)?.as_str().trim();
            seen.insert((gpu_index, pid, name)).then(|| Process {
                vendor: Vendor::Ascend,
                gpu_index,
                pid,
                process_name: name.into(),
                memory_used_mb: number(&matched[4]),
            })
        })
        .collect()
}
