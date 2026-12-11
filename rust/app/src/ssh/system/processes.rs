use std::sync::LazyLock;

use regex::{Captures, Regex};
use serde::Serialize;
use serde_json::{Value, json};

use super::{MIB, Target, sh};

const POSIX_LIST: &str = "ps -eo pid= -o ppid= -o user= -o stat= -o pcpu= -o pmem= -o rss= -o vsz= -o etime= -o args= 2>/dev/null || top -b -n 1 2>/dev/null || ps ww 2>/dev/null || ps 2>/dev/null";
const WINDOWS_LIST: &str = "Get-CimInstance Win32_Process -ErrorAction Stop | Sort-Object KernelModeTime -Descending | Select-Object ProcessId,ParentProcessId,Name,WorkingSetSize | ConvertTo-Json -Compress";

#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Process<'a> {
    pid: u32,
    ppid: u32,
    user: &'a str,
    stat: &'a str,
    cpu_percent: f64,
    mem_percent: f64,
    rss_kb: u64,
    vsz_kb: u64,
    elapsed: &'a str,
    command: &'a str,
}

fn size_kb(value: &str) -> u64 {
    let Some(last) = value.chars().last() else {
        return 0;
    };
    let suffix = last.to_ascii_lowercase();
    let (number, multiplier) = if let Some(index) = "mgtpezy".find(suffix) {
        (
            &value[..value.len() - last.len_utf8()],
            1024_u128.pow(index as u32 + 1) as f64,
        )
    } else {
        (value, 1.0)
    };
    (number.parse::<f64>().unwrap_or_default() * multiplier).round() as u64
}

fn field<'a>(fields: &Captures<'a>, index: usize) -> &'a str {
    fields.get(index).map_or("", |value| value.as_str())
}

fn parse_posix(stdout: &str) -> Vec<Process<'_>> {
    static PS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"^(\d+)\s+(\d+)\s+(\S+)\s+(\S+)\s+([\d.]+)\s+([\d.]+)\s+(\d+)\s+(\d+)\s+(\S+)\s+(.+)$",
        )
        .unwrap()
    });
    static BUSYBOX_TOP: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(\d+)\s+(\d+)\s+(\S+)\s+(\S+)\s+(\d+(?:\.\d+)?[mgtpezy]?)\s+([\d.]+)%?\s+(?:\d+\s+)?([\d.]+)%?\s+(.+)$").unwrap()
    });
    static BUSYBOX_PS: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^(\d+)\s+(\S+)\s+(\d+(?:\.\d+)?[mgtpezy]?)\s+(\S+)\s+(.+)$").unwrap()
    });
    stdout
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            if let Some(fields) = PS.captures(line) {
                return Some(Process {
                    pid: fields[1].parse().ok()?,
                    ppid: fields[2].parse().ok()?,
                    user: field(&fields, 3),
                    stat: field(&fields, 4),
                    cpu_percent: fields[5].parse().ok()?,
                    mem_percent: fields[6].parse().ok()?,
                    rss_kb: fields[7].parse().ok()?,
                    vsz_kb: fields[8].parse().ok()?,
                    elapsed: field(&fields, 9),
                    command: field(&fields, 10),
                });
            }
            if let Some(fields) = BUSYBOX_TOP.captures(line) {
                return Some(Process {
                    pid: fields[1].parse().ok()?,
                    ppid: fields[2].parse().ok()?,
                    user: field(&fields, 3),
                    stat: field(&fields, 4),
                    cpu_percent: fields[7].parse().ok()?,
                    mem_percent: fields[6].parse().ok()?,
                    vsz_kb: size_kb(&fields[5]),
                    command: field(&fields, 8),
                    ..Process::default()
                });
            }
            let fields = BUSYBOX_PS.captures(line)?;
            Some(Process {
                pid: fields[1].parse().ok()?,
                user: field(&fields, 2),
                stat: field(&fields, 4),
                vsz_kb: size_kb(&fields[3]),
                command: field(&fields, 5),
                ..Process::default()
            })
        })
        .collect()
}

pub(super) async fn list(target: &Target) -> Result<Value, String> {
    let command = if target.is_windows() {
        WINDOWS_LIST.into()
    } else {
        sh(POSIX_LIST)
    };
    let result = target.run(command, 12, 64 * MIB, None).await?;
    if !result.succeeded() && result.stdout.is_empty() {
        return Err(result.error("Failed to list processes"));
    }
    if !target.is_windows() {
        return Ok(json!({"success": true, "processes": parse_posix(&result.stdout)}));
    }
    let trimmed = result.stdout.trim();
    let rows: Value = serde_json::from_str(if trimmed.is_empty() { "[]" } else { trimmed })
        .map_err(|_| "Failed to parse process list")?;
    let list = rows
        .as_array()
        .map_or_else(|| std::slice::from_ref(&rows), Vec::as_slice);
    let processes: Vec<_> = list
        .iter()
        .filter_map(|entry| {
            Some(Process {
                pid: entry["ProcessId"].as_u64()?.try_into().ok()?,
                ppid: entry["ParentProcessId"]
                    .as_u64()
                    .and_then(|pid| pid.try_into().ok())
                    .unwrap_or_default(),
                stat: "R",
                rss_kb: entry["WorkingSetSize"]
                    .as_u64()
                    .or_else(|| entry["WorkingSetSize"].as_str()?.parse().ok())
                    .unwrap_or_default()
                    .saturating_add(512)
                    / 1024,
                command: entry["Name"].as_str().unwrap_or_default(),
                ..Process::default()
            })
        })
        .collect();
    Ok(json!({"success": true, "processes": processes}))
}

pub(super) async fn signal(
    target: &Target,
    pid: u32,
    signal: Option<String>,
    nice: Option<f64>,
) -> Result<Value, String> {
    if pid == 0 {
        return Err("Invalid pid".into());
    }
    let signal = signal
        .filter(|signal| !signal.is_empty())
        .unwrap_or_else(|| "TERM".into())
        .to_ascii_uppercase();
    let command = if target.is_windows() {
        if nice.is_some() {
            return Err("renice is not supported on Windows".into());
        }
        let force = match signal.as_str() {
            "TERM" | "15" => "",
            "KILL" | "9" => " -Force",
            _ => return Err(format!("signal {signal} is not supported on Windows")),
        };
        format!("Stop-Process -Id {pid}{force} -ErrorAction Stop")
    } else if let Some(nice) = nice {
        if !(-20.0..=19.0).contains(&nice) {
            return Err("Invalid nice value".into());
        }
        sh(&format!("renice {} -p {pid}", nice as i8))
    } else {
        let flag = match signal.as_str() {
            "TERM" | "15" => "-15".into(),
            "KILL" | "9" => "-9".into(),
            "1" | "2" | "18" | "19" => format!("-{signal}"),
            "STOP" | "CONT" | "HUP" | "INT" | "USR1" | "USR2" => format!("-s {signal}"),
            _ => return Err("Invalid signal".into()),
        };
        sh(&format!("kill {flag} {pid}"))
    };
    let result = target.run(command, 5, MIB, None).await?;
    if result.succeeded() {
        Ok(json!({"success": true, "code": result.code}))
    } else {
        Ok(
            json!({"success": false, "error": result.error("Process action failed"), "code": result.code}),
        )
    }
}
