//! Manual discovery and Wake-on-LAN. Replies are hints only and never grant
//! trust, trigger a connection, disclose a machine name or create a listener.
use super::{AppLock, Command, Ipv4Addr, Manager, Value, field, json};
#[cfg(windows)]
use super::{Plugins, Stdio};
#[cfg(target_os = "macos")]
use super::MacNativePlugins as Plugins;
#[cfg(target_os = "macos")]
#[path = "lan/macos.rs"]
mod macos;
#[cfg(target_os = "macos")]
use macos::subnets;
use std::{collections::BTreeMap, net::{SocketAddr, SocketAddrV4}, time::{Duration, Instant}};
use tokio::{net::UdpSocket, task::JoinSet, time::{timeout, timeout_at}};

const PORT: u16 = 49271;
const PRIVATE_ONLY: &str = "未找到可用的专用局域网，请检查网络类型和设备地址";
const BUSY: &str = "正在搜索或唤醒设备，请稍候";
static LAN: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
// Background lookups never occupy the interactive discovery / wake slot.
// Limit both the number of waiters and the number of neighbour lookups.
static LEARN_QUEUE: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);
static LEARN_WORKER: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

fn reserve(learning: bool) -> Result<tokio::sync::SemaphorePermit<'static>, &'static str> {
    let limiter = if learning { &LEARN_QUEUE } else { &LAN };
    limiter.try_acquire().map_err(|_| BUSY)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Subnet {
    local: Ipv4Addr,
    mask: u32,
}

impl Subnet {
    #[cfg(any(windows, test))]
    fn parse(line: &str) -> Option<Self> {
        let (address, length) = line.trim().split_once('/')?;
        let local = address.parse::<Ipv4Addr>().ok()?;
        let bits = length.parse::<u32>().ok()?;
        Self::new(local, bits)
    }
    fn new(local: Ipv4Addr, bits: u32) -> Option<Self> {
        if !local.is_private() || !(8..=30).contains(&bits) { return None; }
        let subnet = Self { local, mask: u32::MAX << (32 - bits) };
        if !subnet.network().is_private() || !subnet.broadcast().is_private()
            || local == subnet.network() || local == subnet.broadcast() {
            return None;
        }
        Some(subnet)
    }
    fn network(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.local) & self.mask)
    }
    fn broadcast(self) -> Ipv4Addr {
        Ipv4Addr::from(u32::from(self.local) | !self.mask)
    }
    fn contains_peer(self, ip: Ipv4Addr) -> bool {
        ip != self.local && ip > self.network() && ip < self.broadcast()
    }

    async fn send(self, port: u16, data: &[u8]) -> std::io::Result<UdpSocket> {
        let socket = UdpSocket::bind(SocketAddrV4::new(self.local, 0)).await?;
        socket.set_broadcast(true)?;
        socket.set_ttl(1)?;
        socket.send_to(data, SocketAddrV4::new(self.broadcast(), port)).await?;
        Ok(socket)
    }

    async fn discover(self) -> std::io::Result<Vec<(Ipv4Addr, u16, u32, Option<String>, Option<String>)>> {
        let request = format!("TD-LAN/1 {}", uuid::Uuid::new_v4().simple());
        let start = Instant::now();
        let socket = self.send(PORT, request.as_bytes()).await?;
        let until = tokio::time::Instant::now() + Duration::from_millis(1300);
        let mut received = Vec::new();
        let mut data = [0; 128];
        for _ in 0..256 {
            let Ok(Ok((n, SocketAddr::V4(sender)))) = timeout_at(until, socket.recv_from(&mut data)).await else {
                break;
            };
            if self.contains_peer(*sender.ip()) && sender.port() == PORT
                && let Some((port, id, name)) = port_for(&request, &data[..n]) {
                received.push((*sender.ip(), port, start.elapsed().as_millis() as u32, id, name));
            }
        }
        Ok(received)
    }
}

fn port_for(request: &str, data: &[u8]) -> Option<(u16, Option<String>, Option<String>)> {
    let reply = std::str::from_utf8(data).ok()?.strip_prefix(request)?.strip_prefix(' ')?;
    let mut fields = reply.split(' ');
    let digits = fields.next()?;
    let id = match fields.next() {
        Some(id) if id.len() == 12 && id.bytes().all(|c| c.is_ascii_hexdigit()) => Some(id.to_ascii_uppercase()),
        Some(_) => return None,
        None => None,
    };
    let name = match fields.next() {
        Some(s) if !s.is_empty() && s.len() <= 60 &&
            s.chars().all(|ch| ch.is_alphanumeric() || matches!(ch,'-'|'_')) => Some(s.to_owned()),
        Some(_) => return None,
        None => None,
    };
    if fields.next().is_some() { return None; }
    if digits.len() > 5 || !digits.bytes().all(|b| b.is_ascii_digit()) { return None; }
    digits.parse::<u16>().ok().filter(|p| *p != 0).map(|port| (port, id, name))
}

fn magic_packet(mac: &str) -> Option<[u8; 102]> {
    let hex = match mac.len() {
        12 => mac.to_owned(),
        17 => {
            let sep = mac.as_bytes()[2];
            if !matches!(sep, b':' | b'-')
                || !(0..5).all(|i| mac.as_bytes()[i*3+2] == sep) { return None; }
            mac.replace(sep as char, "")
        }
        _ => return None,
    };
    if hex.len() != 12 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) { return None; }
    let mut addr = [0u8; 6];
    for (i, octet) in addr.iter_mut().enumerate() {
        *octet = u8::from_str_radix(&hex[i*2..i*2+2], 16).ok()?;
    }
    if addr[0] & 1 != 0 || addr == [0; 6] { return None; }
    let mut packet = [255; 102];
    for part in packet[6..].chunks_exact_mut(6) { part.copy_from_slice(&addr); }
    Some(packet)
}

fn wake_packet(mac: &str, learned: bool, active: Option<&str>) -> Result<[u8; 102], &'static str> {
    let packet = magic_packet(mac).ok_or("请输入有效的网卡 MAC 地址")?;
    if learned && active.and_then(magic_packet).is_some_and(|current| current != packet) {
        // DHCP may have reassigned the address. An ARP observation alone
        // must never replace the saved address with a new wake target.
        return Err("WAKE_ADAPTER_CHANGED");
    }
    Ok(packet)
}

// Query Windows' network profile in addition to validating IPv4 addresses.
// Use a fixed system script with no interpolated renderer arguments. No
// discovery if the profile is public, ambiguous, missing or unreadable.
#[cfg(windows)]
async fn subnets(peer: Option<Ipv4Addr>) -> Result<Vec<(Subnet, Option<String>)>, String> {
    const SCRIPT: &str = r#"
$ErrorActionPreference='Stop'
$profiles = @(Get-NetConnectionProfile)
$profiles | Group-Object -Property InterfaceIndex | ForEach-Object {
  $net = $_.Group
  if ($net.Count -eq 1 -and $net[0].NetworkCategory -in 'Private','DomainAuthenticated') {
    Get-NetIPAddress -AddressFamily IPv4 -InterfaceIndex $net[0].InterfaceIndex -ErrorAction SilentlyContinue |
      Where-Object { $_.AddressState -eq 'Preferred' -and !$_.SkipAsSource } |
      ForEach-Object {
        $mac = ''
        if ($env:TD_WAKE_PEER) {
          $neighbor = @(Get-NetNeighbor -InterfaceIndex $_.InterfaceIndex -AddressFamily IPv4 -IPAddress $env:TD_WAKE_PEER -State Reachable -ErrorAction SilentlyContinue)
          if ($neighbor.Count -eq 1) { $mac = $neighbor[0].LinkLayerAddress }
        }
        '{0}/{1}|{2}' -f $_.IPAddress,$_.PrefixLength,$mac
      }
  }
}
"#;
    let root = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or(PRIVATE_ONLY)?)
        .join("System32/WindowsPowerShell/v1.0");
    let mut proc = Command::new(root.join("powershell.exe"));
    proc.creation_flags(0x08000000).kill_on_drop(true)
        .env("PSModulePath", root.join("Modules"))
        .env("TD_WAKE_PEER", peer.map(|ip| ip.to_string()).unwrap_or_default())
        .args(["-NoProfile", "-NonInteractive", "-NoLogo", "-Command", SCRIPT])
        .stdin(Stdio::null()).stderr(Stdio::null());
    let out = timeout(Duration::from_secs(8), proc.output()).await
        .map_err(|_| PRIVATE_ONLY)?.map_err(|_| PRIVATE_ONLY)?;
    if !out.status.success() || out.stdout.len() > 8192 { return Err(PRIVATE_ONLY.into()); }
    let networks: Vec<_> = String::from_utf8_lossy(&out.stdout)
        .lines().filter_map(|line| {
            let (cidr, mac) = line.trim().split_once('|')?;
            Some((Subnet::parse(cidr)?, magic_packet(mac).map(|_| mac.to_owned())))
        }).collect();
    if networks.len() > 32 || networks.is_empty() { return Err(PRIVATE_ONLY.into()); }
    Ok(networks)
}

#[tauri::command]
pub(crate) async fn native_lan(
    window: tauri::WebviewWindow, plugin_id: String, command: Value,
) -> Result<Value, String> {
    let operation = field(&command, "type")?;
    let cap = match operation {
        "discover" => "discovery",
        "wake" | "learnWake" => "wake",
        _ => return Err("不支持该局域网操作".into()),
    };
    let learning = operation == "learnWake";
    let _slot = reserve(learning)?;
    let authorize = || -> Result<(), String> {
        if window.label() != "main" { return Err("请在主窗口中操作".into()); }
        window.state::<AppLock>().require_unlocked()?;
        let plugins = window.try_state::<Plugins>().ok_or("扩展不可用")?;
        #[cfg(windows)]
        let plugin = plugins.store.get(&plugin_id)?.ok_or("扩展未启用")?;
        #[cfg(target_os = "macos")]
        let plugin = plugins.installed(&plugin_id)?;
        if !plugin.enabled { return Err("扩展未启用".into()); }
        let entry = &plugin.manifest["main"]["native"];
        if entry["api"] != 2 || entry["kind"] != "desktop"
            || !entry["capabilities"].as_array().is_some_and(|v| v.iter().any(|k| k == cap)) {
            return Err("扩展未声明此局域网功能".into());
        }
        Ok(())
    };
    authorize()?;
    let verified = || {
        let streams = window.try_state::<crate::sunshine::Streams>()?;
        streams.wake_peer(command["sessionId"].as_str()?, &plugin_id)
    };
    let original = if learning { Some(verified().ok_or(PRIVATE_ONLY)?) } else { None };
    let _worker = if learning {
        let permit = timeout(Duration::from_secs(12), LEARN_WORKER.acquire()).await
            .map_err(|_| BUSY)?.map_err(|_| BUSY)?;
        authorize()?;
        if original != verified() { return Err(PRIVATE_ONLY.into()); }
        Some(permit)
    } else { None };
    let peer = match original.as_ref() {
        Some((addr, _)) => Some(addr.parse::<Ipv4Addr>().map_err(|_| PRIVATE_ONLY)?),
        None if cap == "wake" => Some(field(&command,"address")?.parse::<Ipv4Addr>().map_err(|_| PRIVATE_ONLY)?),
        None => None,
    };
    if peer.is_some_and(|ip| !ip.is_private()) { return Err(PRIVATE_ONLY.into()); }
    let entries = subnets(peer).await?;
    authorize()?;
    if let Some(address) = peer {
        let mut links = entries.into_iter().filter(|(net,_)| net.contains_peer(address));
        let (link, mac) = links.next().ok_or(PRIVATE_ONLY)?;
        if links.next().is_some() { return Err("多个网络使用相同网段，无法确定唤醒范围".into()); }
        if learning {
            if original != verified() { return Err(PRIVATE_ONLY.into()); }
            return Ok(json!({"address":address.to_string(),"mac":mac}));
        }
        let data = wake_packet(field(&command,"mac")?, command["learned"] != false, mac.as_deref())?;
        link.send(9, &data).await.map_err(|_| "发送唤醒请求失败")?;
        return Ok(Value::Null);
    }
    let mut tasks = JoinSet::new();
    for (link, _) in entries { tasks.spawn(link.discover()); }
    let mut found = BTreeMap::new();
    let mut sent = false;
    while let Some(task) = tasks.join_next().await {
        if let Ok(Ok(results)) = task {
            sent = true;
            for (addr, port, elapsed, id, name) in results {
                found.entry((addr,port)).or_insert((elapsed,id,name));
            }
        }
    }
    authorize()?;
    if !sent { return Err("未能发送局域网搜索请求".into()); }
    Ok(Value::Array(found.into_iter().take(128).map(|((ip,port),(ms,id,name))| {
        json!({"address":ip.to_string(),"port":port,"latencyMs":ms,"discoveryId":id,"deviceName":name})
    }).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_private_subnets_and_matching_replies_are_accepted() {
        let net = Subnet::parse("192.168.2.10/24").unwrap();
        assert_eq!(net.broadcast(), Ipv4Addr::new(192,168,2,255));
        assert!(!net.contains_peer(net.local));
        assert!(!net.contains_peer(net.broadcast()));
        assert!(!net.contains_peer(Ipv4Addr::new(192,168,3,22)));
        assert!(Subnet::parse("172.16.1.1/8").is_none());
        assert!(Subnet::parse("192.168.0.0/24").is_none());
        assert_eq!(port_for("nonce",b"nonce 9300"), Some((9300, None, None)));
        assert_eq!(port_for("nonce", b"nonce 9300 AABBCCDDEEFF"), Some((9300, Some("AABBCCDDEEFF".into()), None)));
        assert_eq!(port_for("nonce", b"nonce 9300 AABBCCDDEEFF Studio-42").unwrap().2.as_deref(), Some("Studio-42"));
        assert_eq!(port_for("nonce", b"nonce 9300 AABBCCDDEEFF bad\nname"), None);
        assert_eq!(port_for("nonce", b"nonce 9300 untrusted name"), None);
        for data in ["other 80","nonce 0","nonce 99999","nonce 2\n","nonce +42"] {
            assert_eq!(port_for("nonce", data.as_bytes()), None);
        }
    }

    #[test]
    fn background_queue_is_bounded_and_never_excludes_a_manual_wake() {
        let queued: Vec<_> = (0..8).map(|_| reserve(true).unwrap()).collect();
        assert!(reserve(true).is_err());
        let _manual = reserve(false).unwrap();
        assert!(reserve(false).is_err());
        drop(queued);
        assert!(reserve(true).is_ok());
    }

    #[test]
    fn learned_wake_rejects_another_active_adapter_without_overwriting_the_target() {
        let mac = "02ABCD12ABCD";
        let old = magic_packet(mac).unwrap();
        let other = Some("00-11-22-33-44-55");
        assert_eq!(wake_packet(mac, true, other), Err("WAKE_ADAPTER_CHANGED"));
        assert_eq!(wake_packet(mac, true, Some("02-ab-cd-12-ab-cd")), Ok(old));
        assert_eq!(wake_packet(mac, true, None), Ok(old)); // An offline PC normally has no reachable neighbour.
        assert_eq!(wake_packet(mac, false, other), Ok(old)); // Explicit adapter, e.g. a second NIC.
        assert!(wake_packet("00", false, None).is_err());
    }

    #[test]
    fn wake_requires_a_unicast_target_and_repeats_it_exactly_sixteen_times() {
        let packet = magic_packet("02:ab:cd:ef:AB:CD").unwrap();
        assert_eq!(packet[..6], [255;6]);
        assert!(packet[6..].chunks_exact(6).all(|chunk| chunk == [2,171,205,239,171,205]));
        for invalid in ["000000000000","FF:FF:FF:FF:FF:FF","01:ff:00:00:00:00","02-ab-cd-ef:ab-cd"] {
            assert!(magic_packet(invalid).is_none());
        }
    }
}
