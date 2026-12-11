use std::net::{IpAddr, Ipv6Addr, SocketAddr, UdpSocket};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Endpoint {
    pub(super) name: String,
    pub(super) host: String,
    pub(super) port: u16,
    pub(super) tls: bool,
}

impl Endpoint {
    pub(super) fn parse(value: &str) -> Result<Self, String> {
        parse(value).ok_or_else(|| "Byte stream endpoint is invalid".into())
    }

    pub(super) fn local_literal(&self) -> bool {
        self.host == "localhost"
            || self.host.ends_with(".localhost")
            || self
                .host
                .parse()
                .is_ok_and(|ip| blocked(ip) || is_own_address(ip))
    }

    pub(super) async fn resolve(&self, local_approved: bool) -> Result<SocketAddr, String> {
        let addresses: Vec<_> = tokio::net::lookup_host((self.host.as_str(), self.port))
            .await
            .map_err(|_| "Byte stream hostname could not be resolved")?
            .take(65)
            .collect();
        let peer = addresses
            .first()
            .filter(|_| addresses.len() <= 64)
            .ok_or("Byte stream hostname could not be resolved")?;
        // Validate every result before pinning the first literal address.
        for address in &addresses {
            let ip = address.ip();
            if blocked(ip)
                || (is_own_address(ip)
                    && (!local_approved || crate::loopback_control::contains(self.port)))
            {
                return Err(
                    "Byte streams cannot reach local or application control endpoints".into(),
                );
            }
        }
        Ok(*peer)
    }
}

fn parse(value: &str) -> Option<Endpoint> {
    if value.len() > 512 {
        return None;
    }
    let (scheme, authority) = value.split_once("://")?;
    if !matches!(scheme, "tcp" | "tls") {
        return None;
    }
    let (host, port) = authority.rsplit_once(':')?;
    let number: u16 = port.parse().ok()?;
    if number == 0 || number.to_string() != port {
        return None;
    }
    let (host, authority) = if let Some(ip) = host.strip_prefix('[') {
        let ip: Ipv6Addr = ip.strip_suffix(']')?.parse().ok()?;
        let authority = url::Host::<String>::Ipv6(ip).to_string();
        (authority[1..authority.len() - 1].to_owned(), authority)
    } else {
        if !valid_hostname(host) {
            return None;
        }
        (host.to_ascii_lowercase(), host.to_ascii_lowercase())
    };
    Some(Endpoint {
        name: format!("{scheme}://{authority}:{number}"),
        host,
        port: number,
        tls: scheme == "tls",
    })
}

fn valid_hostname(host: &str) -> bool {
    host.parse::<std::net::Ipv4Addr>().is_ok()
        || (!host.is_empty()
            && host.len() <= 253
            && !host
                .bytes()
                .all(|byte| byte.is_ascii_digit() || byte == b'.')
            && host.split('.').all(|label| {
                !label.is_empty()
                    && label.len() <= 63
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label
                        .bytes()
                        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
            }))
}

fn is_own_address(address: IpAddr) -> bool {
    let address = address.to_canonical();
    address.is_loopback() || UdpSocket::bind(SocketAddr::new(address, 0)).is_ok()
}

fn blocked(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            let [first, second, ..] = address.octets();
            first == 0 || first >= 224 || (first == 169 && second == 254)
        }
        IpAddr::V6(address) => {
            let [first, second, ..] = address.segments();
            !address.is_loopback()
                && (url::Host::<String>::Ipv6(address)
                    .to_string()
                    .starts_with("[::")
                    || address.is_multicast()
                    || address.is_unicast_link_local()
                    || first == 0x2002
                    || (first == 0x2001 && second == 0))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_endpoint_authority() {
        assert_eq!(
            Endpoint::parse("tls://Db-01.Example:5432").unwrap().name,
            "tls://db-01.example:5432"
        );
        assert_eq!(
            Endpoint::parse("tcp://[::ffff:127.0.0.1]:1234")
                .unwrap()
                .name,
            "tcp://[::ffff:7f00:1]:1234"
        );
        for address in [
            "tcp://0177.0.0.1:80",
            "tcp://db.example:080",
            "tcp://db.example:65536",
            "tcp://db.example:0",
            "tcp://db.example.:80",
            "tcp://[fe80::1%5]:80",
            "tcp://db.example:80/path",
            "tcp://user@db.example:80",
        ] {
            assert!(Endpoint::parse(address).is_err(), "{address}");
        }
    }

    #[tokio::test]
    async fn local_peer_requires_approval_and_control_ports_stay_blocked() {
        let listener = std::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let endpoint = Endpoint::parse(&format!("tcp://{addr}")).unwrap();
        assert!(endpoint.resolve(false).await.is_err());
        assert_eq!(endpoint.resolve(true).await.unwrap(), addr);
        let _control = crate::loopback_control::register(addr.port());
        assert!(endpoint.resolve(true).await.is_err());
        assert!(
            Endpoint::parse("tcp://[::ffff:169.254.169.254]:80")
                .unwrap()
                .resolve(true)
                .await
                .is_err()
        );
    }
}
