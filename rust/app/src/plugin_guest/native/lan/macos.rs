//! macOS has no Windows network profiles. Only accept live Ethernet/Wi-Fi
//! links with an on-link private IPv4 broadcast. Never use VPNs, bridges,
//! peer-to-peer or loopback interfaces for discovery or wake packets.
use super::{Command, Duration, Ipv4Addr, PRIVATE_ONLY, Subnet, magic_packet, timeout};
use if_addrs::{IfAddr, Interface};
use std::process::Stdio;

fn subnet(interface: &Interface) -> Option<Subnet> {
    let number = interface.name.strip_prefix("en")?;
    if number.is_empty()
        || !number.bytes().all(|c| c.is_ascii_digit())
        || !interface.is_oper_up()
        || interface.is_p2p()
        || interface.index.is_none()
    {
        return None;
    }
    let IfAddr::V4(address) = &interface.addr else {
        return None;
    };
    let net = Subnet::new(address.ip, address.prefixlen.into())?;
    (net.mask == u32::from(address.netmask) && Some(net.broadcast()) == address.broadcast)
        .then_some(net)
}

// Darwin prints octets without leading zeroes. Require a single dynamic
// entry for the exact peer and interface. Never learn from discovery data.
fn neighbor(output: &str, address: Ipv4Addr, interface: &str) -> Option<String> {
    let mut lines = output.lines();
    let mut fields = lines.next()?.split_ascii_whitespace();
    if lines.next().is_some()
        || fields.next()? != "?"
        || fields.next()? != format!("({address})")
        || fields.next()? != "at"
    {
        return None;
    }
    let raw = fields.next()?;
    if fields.next()? != "on"
        || fields.next()? != interface
        || !fields.all(|v| matches!(v, "ifscope" | "[ethernet]"))
    {
        return None;
    }
    let mut octets = raw.split(':');
    let mut mac = String::with_capacity(12);
    for _ in 0..6 {
        let octet = octets.next()?;
        if !(1..=2).contains(&octet.len()) || !octet.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        if octet.len() == 1 {
            mac.push('0');
        }
        mac.push_str(octet);
    }
    if octets.next().is_some() {
        return None;
    }
    magic_packet(&mac).map(|_| mac.to_ascii_uppercase())
}

async fn lookup(address: Ipv4Addr, interface: &str) -> Option<String> {
    // A numeric, read-only lookup in the kernel cache; no DNS or extra traffic.
    let result = timeout(
        Duration::from_secs(2),
        Command::new("/usr/sbin/arp")
            .env_clear()
            .arg("-n")
            .arg(address.to_string())
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output(),
    )
    .await
    .ok()?
    .ok()?;
    if !result.status.success() || result.stdout.len() > 1024 {
        return None;
    }
    neighbor(
        std::str::from_utf8(&result.stdout).ok()?,
        address,
        interface,
    )
}

pub(super) async fn subnets(
    peer: Option<Ipv4Addr>,
) -> Result<Vec<(Subnet, Option<String>)>, String> {
    let interfaces = if_addrs::get_if_addrs().map_err(|_| PRIVATE_ONLY)?;
    let links: Vec<_> = interfaces
        .iter()
        .filter_map(|interface| {
            let net = subnet(interface)?;
            peer.is_none_or(|ip| net.contains_peer(ip))
                .then_some((net, &interface.name))
        })
        .collect();
    if links.is_empty() || links.len() > 32 {
        return Err(PRIVATE_ONLY.into());
    }
    // If links overlap, the shared wake handler rejects the ambiguous peer.
    if let (Some(ip), [(net, name)]) = (peer, links.as_slice()) {
        return Ok(vec![(*net, lookup(ip, name).await)]);
    }
    Ok(links.into_iter().map(|(net, _)| (net, None)).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use if_addrs::{IfOperStatus, Ifv4Addr};

    #[test]
    fn macos_lan_requires_a_private_broadcast_link() {
        let mut link = Interface {
            name: "en0".into(),
            index: Some(4),
            oper_status: IfOperStatus::Up,
            is_p2p: false,
            addr: IfAddr::V4(Ifv4Addr {
                ip: Ipv4Addr::new(192, 168, 1, 12),
                netmask: Ipv4Addr::new(255, 255, 255, 0),
                prefixlen: 24,
                broadcast: Some(Ipv4Addr::new(192, 168, 1, 255)),
            }),
        };
        assert_eq!(subnet(&link), Subnet::parse("192.168.1.12/24"));
        for name in ["lo0", "utun1", "bridge0", "en", "en0.1", "awdl0"] {
            link.name = name.into();
            assert!(subnet(&link).is_none());
        }
        link.name = "en12".into();
        link.is_p2p = true;
        assert!(subnet(&link).is_none());
        link.is_p2p = false;
        link.oper_status = IfOperStatus::Down;
        assert!(subnet(&link).is_none());
        link.oper_status = IfOperStatus::Up;
        if let IfAddr::V4(v4) = &mut link.addr {
            v4.broadcast = Some(Ipv4Addr::BROADCAST);
        }
        assert!(subnet(&link).is_none());
    }

    #[test]
    fn macos_lan_accepts_only_same_interface_dynamic_neighbors() {
        let ip = Ipv4Addr::new(192, 168, 1, 99);
        let line = "? (192.168.1.99) at 2:0:f:aa:34:b on en0 ifscope [ethernet]";
        assert_eq!(neighbor(line, ip, "en0").as_deref(), Some("02000FAA340B"));
        assert!(neighbor(line, ip, "en1").is_none());
        assert!(neighbor(line, Ipv4Addr::new(192, 168, 1, 100), "en0").is_none());
        for raw in [
            "(incomplete)",
            "1:2:3:4:5:6",
            "0:0:0:0:0:0",
            "2:3:4:5:6",
            "2:3:4:5:6:f:7",
        ] {
            assert!(neighbor(&line.replace("2:0:f:aa:34:b", raw), ip, "en0").is_none());
        }
        assert!(neighbor(&format!("{line}\n{line}"), ip, "en0").is_none());
        assert!(neighbor(&line.replace("ifscope", "permanent"), ip, "en0").is_none());
    }
}
