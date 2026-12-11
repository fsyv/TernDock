use std::{
    collections::{HashMap, HashSet},
    sync::LazyLock,
};

use regex::Regex;
use serde::Serialize;
use serde_json::{Value, json};

use super::{MIB, Target, sh};

const POSIX: &str = r#"
printf '%s\n' __NC_PORTS_BEGIN__
if command -v ss >/dev/null 2>&1; then
  printf '%s\n' __NC_SS__
  ss -H -tulnp 2>/dev/null || ss -tulnp 2>/dev/null || true
fi
if command -v netstat >/dev/null 2>&1; then
  printf '%s\n' __NC_NETSTAT__
  if netstat -lntup 2>/dev/null; then :
  elif netstat -lntp 2>/dev/null; then netstat -lnup 2>/dev/null || true
  elif netstat -anv -p tcp >/dev/null 2>&1; then
    netstat -anv -p tcp 2>/dev/null | grep -i LISTEN || true
    netstat -anv -p udp 2>/dev/null || true
  else
    netstat -anp 2>/dev/null | grep -Ei 'LISTEN|^udp' || netstat -an 2>/dev/null | grep -Ei 'LISTEN|^udp' || true
  fi
fi
if command -v lsof >/dev/null 2>&1; then
  printf '%s\n' __NC_LSOF__
  lsof -nP -iTCP -sTCP:LISTEN 2>/dev/null || true
  lsof -nP -iUDP -sUDP:Idle 2>/dev/null || true
fi
printf '%s\n' __NC_PORTS_END__
"#;

const WINDOWS: &str = r#"
$rows = @()
$rows += @(Get-NetTCPConnection -State Listen -ErrorAction SilentlyContinue | Select-Object LocalAddress,LocalPort,OwningProcess,@{Name='Protocol';Expression={'tcp'}})
$rows += @(Get-NetUDPEndpoint -ErrorAction SilentlyContinue | Where-Object {
  $a = [string]$_.LocalAddress
  $a -in '0.0.0.0', '::', '*', '127.0.0.1', '::1' -or $_.LocalPort -lt 49152
} | Select-Object LocalAddress,LocalPort,OwningProcess,@{Name='Protocol';Expression={'udp'}})
ConvertTo-Json -InputObject $rows -Compress
"#;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
enum Protocol {
    Tcp,
    Tcp6,
    Udp,
    Udp6,
}

impl Protocol {
    fn parse(text: &str) -> Option<Self> {
        match text.to_ascii_lowercase().as_str() {
            "tcp" | "tcp4" => Some(Self::Tcp),
            "tcp6" | "tcp46" => Some(Self::Tcp6),
            "udp" | "udp4" => Some(Self::Udp),
            "udp6" | "udp46" => Some(Self::Udp6),
            _ => None,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Tcp6 => "tcp6",
            Self::Udp => "udp",
            Self::Udp6 => "udp6",
        }
    }

    fn udp(self) -> bool {
        matches!(self, Self::Udp | Self::Udp6)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Socket<'a> {
    protocol: Protocol,
    address: &'a str,
    port: u16,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Port<'a> {
    id: String,
    protocol: Protocol,
    address: &'a str,
    port: u16,
    pid: Option<u32>,
    process_name: &'a str,
}

#[derive(Default)]
struct Ports<'a> {
    rows: Vec<Port<'a>>,
    indices: HashMap<(Socket<'a>, Option<u32>), usize>,
    named: HashSet<Socket<'a>>,
}

impl<'a> Ports<'a> {
    fn add(&mut self, socket: Socket<'a>, pid: Option<u32>, process_name: &'a str) {
        let pid = pid.filter(|pid| *pid > 0);
        if pid.is_some() {
            self.named.insert(socket);
        }
        let key = (socket, pid);
        if let Some(index) = self.indices.get(&key) {
            if self.rows[*index].process_name.is_empty() {
                self.rows[*index].process_name = process_name;
            }
            return;
        }
        self.indices.insert(key, self.rows.len());
        self.rows.push(Port {
            id: format!(
                "{}|{}|{}|{}",
                socket.protocol.name(),
                socket.address,
                socket.port,
                pid.map_or_else(|| "-".into(), |pid| pid.to_string())
            ),
            protocol: socket.protocol,
            address: socket.address,
            port: socket.port,
            pid,
            process_name,
        });
    }

    fn sorted(mut self) -> Vec<Port<'a>> {
        self.rows.retain(|row| {
            row.pid.is_some()
                || !self.named.contains(&Socket {
                    protocol: row.protocol,
                    address: row.address,
                    port: row.port,
                })
        });
        self.rows.sort_by_key(|row| (row.port, row.protocol));
        self.rows
    }
}

fn address(host: &str) -> &str {
    let host = host.split('%').next().unwrap_or_default();
    match host {
        "" | "0.0.0.0" | "::" => "*",
        _ => host,
    }
}

fn socket(text: &str, protocol: Protocol) -> Option<Socket<'_>> {
    let (host, port) = text.rsplit_once([':', '.'])?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host);
    Some(Socket {
        protocol,
        address: address(host),
        port: port.parse().ok()?,
    })
}

fn wildcard(peer: &str) -> bool {
    matches!(peer, "*.*" | "*:*" | "0.0.0.0:*" | ":::*" | "[::]:*" | "*.")
}

fn ss<'a>(line: &'a str, ports: &mut Ports<'a>) {
    static PROCESS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"\("([^"]+)",pid=(\d+)"#).unwrap());
    let mut parts = line.split_whitespace();
    let Some(protocol) = parts.next().and_then(Protocol::parse) else {
        return;
    };
    let Some(state) = parts.next() else { return };
    let has_state = state.parse::<u64>().is_err();
    let state = state.to_ascii_uppercase();
    if has_state
        && ((!protocol.udp() && state != "LISTEN")
            || (protocol.udp() && !matches!(state.as_str(), "UNCONN" | "IDLE" | "LISTEN")))
    {
        return;
    }
    let Some(socket) = parts
        .nth(if has_state { 2 } else { 1 })
        .and_then(|local| socket(local, protocol))
    else {
        return;
    };
    let Some(peer) = parts.next() else { return };
    if protocol.udp() && !wildcard(peer) {
        return;
    }
    let mut entries = PROCESS.captures_iter(line).peekable();
    if entries.peek().is_none() {
        ports.add(socket, None, "");
    }
    for entry in entries {
        ports.add(
            socket,
            entry[2].parse().ok(),
            entry.get(1).unwrap().as_str(),
        );
    }
}

fn netstat<'a>(line: &'a str, ports: &mut Ports<'a>) {
    static ROW: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^(\S+)\s+\d+\s+\d+\s+(\S+)\s+(\S+)(?:\s+(.*))?$").unwrap());
    let Some(fields) = ROW.captures(line) else {
        return;
    };
    let Some(protocol) = Protocol::parse(&fields[1]) else {
        return;
    };
    let Some(socket) = socket(fields.get(2).unwrap().as_str(), protocol) else {
        return;
    };
    let rest = fields.get(4).map_or("", |part| part.as_str());
    let next = rest.split_whitespace().next().unwrap_or_default();
    if (!protocol.udp() && !next.eq_ignore_ascii_case("LISTEN"))
        || (protocol.udp() && !wildcard(&fields[3]))
    {
        return;
    }
    let pid_field = if next.eq_ignore_ascii_case("LISTEN") {
        rest[next.len()..].trim_start()
    } else {
        rest
    };
    let (pid, process) = pid_field
        .split_once('/')
        .and_then(|(pid, name)| Some((Some(pid.parse().ok()?), name)))
        .unwrap_or((None, ""));
    ports.add(socket, pid, process);
}

fn lsof<'a>(line: &'a str, ports: &mut Ports<'a>) {
    let mut parts = line.split_whitespace();
    let Some(process) = parts.next() else { return };
    let Some(pid) = parts.next().and_then(|part| part.parse().ok()) else {
        return;
    };
    let Some(kind) = parts.nth(2) else { return };
    let Some(node) = parts.nth(2) else { return };
    let Some(mut local) = parts.next() else {
        return;
    };
    let node = if local.eq_ignore_ascii_case("TCP") || local.eq_ignore_ascii_case("UDP") {
        let next = local;
        let Some(value) = parts.next() else { return };
        local = value;
        next
    } else {
        node
    };
    if local.contains("->") {
        return;
    }
    let ipv6 = kind.eq_ignore_ascii_case("IPv6") || local.starts_with('[');
    let listening = parts.any(|part| part.eq_ignore_ascii_case("(LISTEN)"));
    let protocol = if node.eq_ignore_ascii_case("UDP") {
        if ipv6 { Protocol::Udp6 } else { Protocol::Udp }
    } else if listening {
        if ipv6 { Protocol::Tcp6 } else { Protocol::Tcp }
    } else {
        return;
    };
    if let Some(socket) = socket(local, protocol) {
        ports.add(socket, Some(pid), process);
    }
}

fn posix(stdout: &str) -> Vec<Port<'_>> {
    type Collector = for<'a> fn(&'a str, &mut Ports<'a>);
    let mut ports = Ports::default();
    let mut collector: Option<Collector> = None;
    for line in stdout
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
    {
        match line {
            "__NC_SS__" => collector = Some(ss),
            "__NC_NETSTAT__" => collector = Some(netstat),
            "__NC_LSOF__" => collector = Some(lsof),
            "__NC_PORTS_END__" => break,
            _ => {
                if let Some(parse) = collector {
                    parse(line, &mut ports);
                }
            }
        }
    }
    if ports.rows.is_empty() {
        for parse in [ss as Collector, netstat, lsof] {
            for line in stdout.lines().map(str::trim) {
                parse(line, &mut ports);
            }
            if !ports.rows.is_empty() {
                break;
            }
        }
    }
    ports.sorted()
}

fn windows(rows: &[Value]) -> Vec<Port<'_>> {
    let mut ports = Ports::default();
    for row in rows {
        let Some(port) = row["LocalPort"]
            .as_u64()
            .and_then(|value| value.try_into().ok())
        else {
            continue;
        };
        let ip = row["LocalAddress"].as_str().unwrap_or("*");
        let udp = row["Protocol"].as_str() == Some("udp");
        let protocol = match (udp, ip.contains(':')) {
            (true, true) => Protocol::Udp6,
            (true, false) => Protocol::Udp,
            (false, true) => Protocol::Tcp6,
            (false, false) => Protocol::Tcp,
        };
        ports.add(
            Socket {
                protocol,
                address: address(ip),
                port,
            },
            row["OwningProcess"]
                .as_u64()
                .and_then(|pid| pid.try_into().ok()),
            "",
        );
    }
    ports.sorted()
}

pub(super) async fn list(target: &Target) -> Result<Value, String> {
    let command = if target.is_windows() {
        WINDOWS.into()
    } else {
        sh(POSIX)
    };
    let result = target.run(command, 12, 16 * MIB, None).await?;
    if target.is_windows() {
        let data = serde_json::from_str::<Vec<Value>>(&result.stdout)
            .map_err(|_| result.error("Failed to list ports"))?;
        return Ok(json!({"success": true, "ports": windows(&data)}));
    }
    Ok(json!({"success": true, "ports": posix(&result.stdout)}))
}
