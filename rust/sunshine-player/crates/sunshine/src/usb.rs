// SPDX-License-Identifier: GPL-3.0-or-later
//! Foundation Sunshine's paired, reverse USB/IP channel. The token is
//! deliberately not serializable or printable and never crosses the app IPC.
use crate::{Error, PairedHost, Result};
use rustls::ClientConfig;
use serde::{Deserialize, Serialize};
use std::{sync::Arc, time::Duration};
use zeroize::Zeroizing;

const CAPABILITY: &str = "api/v1/usb-forwarding";

#[derive(Deserialize)]
struct Capability<'a> {
    version: u32,
    enabled: bool,
    available: bool,
    port: Option<u16>,
    token: Option<&'a str>,
}

pub enum Availability<T = Tunnel> {
    Disabled,
    Unavailable,
    Ready(T),
}

pub struct Tunnel {
    pub host: String,
    pub port: u16,
    pub tls: Arc<ClientConfig>,
    token: Zeroizing<String>,
}

impl PairedHost {
    pub fn usb_forwarding(&self) -> Result<Availability> {
        let response = Zeroizing::new(self.transport.get_bytes(
            &self.endpoint,
            CAPABILITY,
            CAPABILITY,
            4096,
            Duration::from_secs(5),
        )?);
        let (port, token) = match parse(&response)? {
            Availability::Disabled => return Ok(Availability::Disabled),
            Availability::Unavailable => return Ok(Availability::Unavailable),
            Availability::Ready(creds) => creds,
        };
        let url = self.endpoint.path(CAPABILITY);
        let hostname = url.host_str().ok_or(Error::Address)?;
        Ok(Availability::Ready(Tunnel {
            host: hostname.trim_matches(['[', ']']).to_owned(),
            port,
            tls: self.transport.paired_tls()?,
            token: Zeroizing::new(token.to_owned()),
        }))
    }
}

fn parse(input: &[u8]) -> Result<Availability<(u16, &str)>> {
    let caps: Capability<'_> =
        serde_json::from_slice(input).map_err(|_| Error::Response(CAPABILITY))?;
    if caps.version != 1 || (!caps.enabled && caps.available) {
        return Err(Error::Response(CAPABILITY));
    }
    if !caps.enabled {
        return Ok(Availability::Disabled);
    }
    if !caps.available {
        return Ok(Availability::Unavailable);
    }
    let port = caps
        .port
        .filter(|p| *p >= 1024)
        .ok_or(Error::Response(CAPABILITY))?;
    let token = caps
        .token
        .filter(|s| s.len() == 64 && s.bytes().all(|ch| ch.is_ascii_hexdigit()))
        .ok_or(Error::Response(CAPABILITY))?;
    Ok(Availability::Ready((port, token)))
}

pub fn valid_bus_id(id: &str) -> bool {
    let Some((bus, port)) = id.split_once('-') else {
        return false;
    };
    let positive = |s: &str| {
        s.bytes().all(|ch| ch.is_ascii_digit()) && !s.starts_with('0') && s.parse::<u16>().is_ok()
    };
    id.len() <= 31 && positive(bus) && port.split('.').all(positive)
}

impl Tunnel {
    pub fn forward_line(&self, busid: &str) -> Result<Zeroizing<Vec<u8>>> {
        encode(&self.token, busid)
    }
}

fn encode(token: &str, busid: &str) -> Result<Zeroizing<Vec<u8>>> {
    if !valid_bus_id(busid) {
        return Err(Error::Response(CAPABILITY));
    }
    #[derive(Serialize)]
    struct Forward<'a> {
        op: &'static str,
        token: &'a str,
        busid: &'a str,
    }
    let mut line = Zeroizing::new(Vec::with_capacity(160));
    serde_json::to_writer(
        &mut *line,
        &Forward {
            op: "forward",
            token,
            busid,
        },
    )
    .map_err(|_| Error::Response(CAPABILITY))?;
    line.push(b'\n');
    Ok(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distinguishes_disabled_unavailable_and_provisioned_hosts() {
        assert!(matches!(
            parse(br#"{"version":1,"enabled":false,"available":false}"#),
            Ok(Availability::Disabled)
        ));
        assert!(matches!(
            parse(br#"{"version":1,"enabled":true,"available":false}"#),
            Ok(Availability::Unavailable)
        ));
        let token = "a2".repeat(32);
        let body = serde_json::json!({"version":1,"enabled":true,"available":true,"port":58997,"token":token}).to_string();
        assert!(matches!(parse(body.as_bytes()), Ok(Availability::Ready((58997,t))) if t == token));
        for malformed in [
            body.replace("58997", "0"),
            body.replace(&token, "short"),
            body.replace("\"version\":1", "\"version\":2"),
        ] {
            assert!(parse(malformed.as_bytes()).is_err());
        }
    }

    #[test]
    fn request_is_one_bounded_line_for_a_single_bus() {
        for invalid in [
            "", "0-1", "1-0", "1-2\n", "1-...", "1-٢", "1-2.0", "-1", "1-65536",
        ] {
            assert!(encode("demo", invalid).is_err());
        }
        assert_eq!(
            &*encode("demo", "1-2.3").unwrap(),
            b"{\"op\":\"forward\",\"token\":\"demo\",\"busid\":\"1-2.3\"}\n"
        );
    }
}
