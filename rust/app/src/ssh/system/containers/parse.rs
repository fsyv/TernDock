use std::{collections::HashSet, sync::LazyLock};

use chrono::{DateTime, SecondsFormat};
use regex::Regex;
use serde_json::{Map, Value, json};

fn records(text: &str) -> Vec<Value> {
    fn add(rows: &mut Vec<Value>, record: Value) {
        match record {
            Value::Array(records) => rows.extend(records.into_iter().filter(Value::is_object)),
            Value::Object(_) => rows.push(record),
            _ => {}
        }
    }
    let mut rows = Vec::new();
    if let Ok(record) = serde_json::from_str(text) {
        add(&mut rows, record);
    } else {
        for line in text.lines() {
            if let Ok(record) = serde_json::from_str(line.trim().trim_end_matches(',')) {
                add(&mut rows, record);
            }
        }
    }
    rows
}

fn present<'a>(object: &'a Value, fields: &[&str]) -> Option<&'a Value> {
    fields
        .iter()
        .find_map(|name| object.get(name).filter(|value| !value.is_null()))
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::Number(number) => number.as_f64().is_some_and(|number| number != 0.0),
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

fn first<'a>(object: &'a Value, fields: &[&str]) -> Option<&'a Value> {
    fields
        .iter()
        .find_map(|name| object.get(name).filter(|value| truthy(value)))
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(value) => value.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(values) => values.iter().map(text).collect::<Vec<_>>().join(","),
        value => value.to_string(),
    }
}

fn field(object: &Value, fields: &[&str]) -> String {
    first(object, fields).map(text).unwrap_or_default()
}

fn numeric(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|value| f64::is_finite(*value))
}

fn whole(value: &Value) -> Option<u32> {
    let number = numeric(value)?;
    (number >= 1.0 && number <= f64::from(u32::MAX) && number.fract() == 0.0)
        .then_some(number as u32)
}

fn port(value: &Value) -> Option<u32> {
    whole(value).filter(|value| *value <= u32::from(u16::MAX))
}

fn container_ports(row: &Value) -> String {
    let ports = present(row, &["Ports", "ports"]);
    if let Some(value) = ports.and_then(Value::as_str) {
        return value.into();
    }
    let mut labels = Vec::new();
    let mut seen = HashSet::new();
    let mut published = Vec::new();
    for mapping in ports.and_then(Value::as_array).into_iter().flatten() {
        let Some(container_port) = present(
            mapping,
            &[
                "container_port",
                "containerPort",
                "ContainerPort",
                "PrivatePort",
            ],
        )
        .and_then(port) else {
            continue;
        };
        let host_port = present(
            mapping,
            &["host_port", "hostPort", "HostPort", "PublicPort"],
        )
        .and_then(port);
        let range = present(mapping, &["range", "Range"])
            .and_then(whole)
            .unwrap_or(1);
        if range > 65536 - container_port || host_port.is_some_and(|host| range > 65536 - host) {
            continue;
        }
        let host = field(mapping, &["host_ip", "hostIP", "HostIP", "HostIp", "IP"]);
        let host = match host.trim() {
            "" => "0.0.0.0".to_owned(),
            ip if ip.contains(':') && !ip.starts_with('[') => format!("[{ip}]"),
            ip => ip.into(),
        };
        let protocols = field(mapping, &["protocol", "Protocol", "Type"]);
        let protocols: Vec<_> = protocols
            .split(',')
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .collect();
        let protocols = if protocols.is_empty() {
            vec!["tcp"]
        } else {
            protocols
        };
        let label_for = |port: u32| {
            if range > 1 {
                format!("{port}-{}", port + range - 1)
            } else {
                port.to_string()
            }
        };
        let container = label_for(container_port);
        for protocol in protocols {
            let label = host_port.map_or_else(
                || format!("{container}/{protocol}"),
                |host_port| format!("{host}:{}->{container}/{protocol}", label_for(host_port)),
            );
            if seen.insert(label.clone()) {
                labels.push(label);
                published.push((
                    protocol.to_owned(),
                    container_port..=container_port + range - 1,
                ));
            }
        }
    }
    let mut exposed = Vec::new();
    if let Some(entries) =
        present(row, &["ExposedPorts", "exposedPorts"]).and_then(Value::as_object)
    {
        for (label, value) in entries {
            if let Some((number, protocol)) = label.split_once('/') {
                if let Some(port) = number.trim().parse::<u16>().ok().filter(|port| *port > 0) {
                    let protocol = if protocol.trim().is_empty() {
                        "tcp"
                    } else {
                        protocol.trim()
                    };
                    exposed.push((u32::from(port), protocol.to_owned()));
                }
            } else if let Some(port) = label.parse::<u16>().ok().filter(|port| *port > 0) {
                if let Some(protocols) = value.as_array().filter(|entries| !entries.is_empty()) {
                    for entry in protocols {
                        let name = if truthy(entry) {
                            text(entry)
                        } else {
                            "tcp".into()
                        };
                        if !name.trim().is_empty() {
                            exposed.push((u32::from(port), name.trim().into()));
                        }
                    }
                } else {
                    exposed.push((u32::from(port), "tcp".into()));
                }
            }
        }
    }
    exposed.sort();
    for (port, name) in exposed {
        if !published
            .iter()
            .any(|(protocol, range)| protocol == &name && range.contains(&port))
        {
            let label = format!("{port}/{name}");
            if seen.insert(label.clone()) {
                labels.push(label);
            }
        }
    }
    labels.join(", ")
}

pub(super) fn containers(stdout: &str) -> Vec<Value> {
    records(stdout)
        .iter()
        .filter_map(|row| {
            let id = field(row, &["ID", "Id"]);
            let name = row["Names"].as_array().map_or_else(
                || field(row, &["Names", "Name"]),
                |names| names.first().map(text).unwrap_or_default(),
            );
            let name = name.strip_prefix('/').unwrap_or(&name);
            if id.is_empty() && name.is_empty() {
                return None;
            }
            Some(json!({
                "id": id, "name": name, "image": field(row, &["Image"]),
                "status": field(row, &["Status", "State"]), "state": field(row, &["State"]),
                "ports": container_ports(row), "createdAt": field(row, &["CreatedAt", "Created"]),
            }))
        })
        .collect()
}

fn format_bytes(mut value: f64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    value = if unit == 0 || value >= 10.0 {
        (value + 0.5).floor()
    } else {
        (value * 10.0 + 0.5).floor() / 10.0
    };
    format!("{value}{}", UNITS[unit])
}

fn percentage(row: &Value, fields: &[&str]) -> f64 {
    static PREFIX: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^[+-]?(?:\d+(?:\.\d*)?|\.\d+)(?:[eE][+-]?\d+)?").unwrap());
    let Some(value) = present(row, fields) else {
        return 0.0;
    };
    value
        .as_f64()
        .or_else(|| {
            PREFIX
                .find(value.as_str()?.trim_start())?
                .as_str()
                .parse()
                .ok()
        })
        .filter(|number| number.is_finite())
        .unwrap_or_default()
}

fn byte_pair(a: &Value, b: &Value) -> Option<String> {
    Some(format!(
        "{} / {}",
        format_bytes(a.as_f64()?),
        format_bytes(b.as_f64()?)
    ))
}

fn network_usage(row: &Value) -> Option<String> {
    let interfaces = first(row, &["Network", "network"])?.as_object()?;
    let (mut rx, mut tx, mut saw_bytes) = (0.0, 0.0, false);
    for interface in interfaces.values() {
        let received = present(interface, &["RxBytes", "rx_bytes"]).and_then(Value::as_f64);
        let sent = present(interface, &["TxBytes", "tx_bytes"]).and_then(Value::as_f64);
        saw_bytes |= received.is_some() || sent.is_some();
        rx += received.unwrap_or_default();
        tx += sent.unwrap_or_default();
    }
    saw_bytes.then(|| format!("{} / {}", format_bytes(rx), format_bytes(tx)))
}

pub(super) fn stats(stdout: &str) -> Vec<Value> {
    records(stdout).iter().filter_map(|row| {
        let id = field(row, &["ID", "Id", "id", "ContainerID", "Container"]);
        let name = field(row, &["Name", "name"]);
        if id.is_empty() && name.is_empty() { return None; }
        let mem = byte_pair(&row["MemUsage"], &row["MemLimit"]).unwrap_or_else(|| field(row, &["MemUsage", "mem_usage"]));
        let net = first(row, &["NetIO", "net_io", "netio"]).map(text)
            .or_else(|| network_usage(row)).or_else(|| byte_pair(&row["NetInput"], &row["NetOutput"])).unwrap_or_default();
        let block = first(row, &["BlockIO", "block_io"]).map(text)
            .or_else(|| byte_pair(&row["BlockInput"], &row["BlockOutput"])).unwrap_or_default();
        Some(json!({
            "id": id, "name": name, "cpuPercent": percentage(row, &["CPUPerc", "cpu_percent", "CPU"]),
            "memUsage": mem, "memPercent": percentage(row, &["MemPerc", "mem_percent"]),
            "netIO": net, "blockIO": block,
            "pids": first(row, &["PIDs", "Pids", "pids"]).and_then(numeric).unwrap_or_default(),
        }))
    }).collect()
}

fn image_aliases(row: &Value) -> Vec<(String, String)> {
    if truthy(&row["Repository"]) || truthy(&row["Tag"]) {
        return vec![(field(row, &["Repository"]), field(row, &["Tag"]))];
    }
    let aliases = row["Names"]
        .as_array()
        .filter(|names| !names.is_empty())
        .or_else(|| row["RepoTags"].as_array());
    let aliases: Vec<_> = aliases
        .into_iter()
        .flatten()
        .filter(|value| truthy(value))
        .map(|value| {
            let name = text(value);
            match name.rsplit_once(':') {
                Some((repository, tag)) if !tag.contains('/') => (repository.into(), tag.into()),
                _ => (name, String::new()),
            }
        })
        .collect();
    if aliases.is_empty() {
        vec![(String::new(), String::new())]
    } else {
        aliases
    }
}

fn image_created(row: &Value) -> String {
    if let Some(value) = first(row, &["CreatedAt", "CreatedSince"]) {
        return text(value);
    }
    if let Some(seconds) = row["Created"].as_f64() {
        let timestamp = if seconds > 1e12 {
            seconds
        } else {
            seconds * 1000.0
        };
        return DateTime::from_timestamp_millis(timestamp as i64)
            .map(|time| time.to_rfc3339_opts(SecondsFormat::Millis, true))
            .unwrap_or_default();
    }
    row["Created"].as_str().unwrap_or_default().into()
}

pub(super) fn images(stdout: &str) -> Vec<Value> {
    let mut images = Vec::new();
    for row in records(stdout) {
        let id = field(&row, &["ID", "Id"]);
        let size = row["Size"]
            .as_f64()
            .map_or_else(|| field(&row, &["Size"]), format_bytes);
        let created = image_created(&row);
        let digest = first(&row, &["Digest"])
            .or_else(|| row["RepoDigests"].get(0))
            .map(text)
            .unwrap_or_default();
        for (repository, tag) in image_aliases(&row) {
            let name = match (repository.is_empty(), tag.is_empty()) {
                (false, false) => format!("{repository}:{tag}"),
                (false, true) => repository.clone(),
                (true, false) => tag.clone(),
                (true, true) => id.clone(),
            };
            if !name.is_empty() {
                images.push(json!({"id": id, "repository": repository, "tag": tag, "size": size, "createdAt": created, "digest": digest, "name": name}));
            }
        }
    }
    images
}

fn select_fields(value: &Value, fields: &[(&str, &str)]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|(from, to)| Some(((*to).into(), value.get(from)?.clone())))
        .collect()
}

pub(super) fn inspect(stdout: &str, image: bool) -> Result<Value, String> {
    let error = if image {
        "Failed to parse image inspect output"
    } else {
        "Failed to parse inspect output"
    };
    let parsed: Value = serde_json::from_str(if stdout.trim().is_empty() {
        "[]"
    } else {
        stdout
    })
    .map_err(|_| error)?;
    let info = parsed
        .as_array()
        .map_or(&parsed, |values| values.first().unwrap_or(&Value::Null));
    if !truthy(info) {
        return Ok(Value::Null);
    }
    let result = if image {
        let mut fields = select_fields(
            info,
            &[
                ("Id", "id"),
                ("RepoTags", "repoTags"),
                ("RepoDigests", "repoDigests"),
                ("Created", "created"),
                ("Size", "size"),
                ("Architecture", "architecture"),
                ("Os", "os"),
                ("RootFS", "rootfs"),
            ],
        );
        fields.insert(
            "config".into(),
            Value::Object(select_fields(
                &info["Config"],
                &[
                    ("Env", "env"),
                    ("Cmd", "cmd"),
                    ("Entrypoint", "entrypoint"),
                    ("WorkingDir", "workingDir"),
                    ("ExposedPorts", "exposedPorts"),
                    ("Labels", "labels"),
                ],
            )),
        );
        if let Some(history) = info["History"].as_array() {
            fields.insert(
                "history".into(),
                Value::Array(history.iter().take(5).cloned().collect()),
            );
        }
        fields
    } else {
        let mut fields = select_fields(
            info,
            &[
                ("Id", "id"),
                ("Name", "name"),
                ("State", "state"),
                ("NetworkSettings", "network"),
                ("Mounts", "mounts"),
                ("Created", "created"),
                ("Path", "path"),
                ("Args", "args"),
            ],
        );
        fields.extend(select_fields(
            &info["Config"],
            &[("Image", "image"), ("Env", "env"), ("Labels", "labels")],
        ));
        fields.extend(select_fields(
            &info["HostConfig"],
            &[("RestartPolicy", "restartPolicy")],
        ));
        fields
    };
    Ok(Value::Object(result))
}
