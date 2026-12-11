use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::digest::{SHA256, digest};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{WebviewWindow, ipc::Channel};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::ssh::{
    SshOptions, TerminalEvent, Transport, authenticate, message, metrics::now, proxy,
};

static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| Semaphore::new(16));

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Probe {
    pub protocol: String,
    hostname: String,
    port: Option<u16>,
    proxy: Option<proxy::Proxy>,
    jump_hosts: Vec<Value>,
    known_hosts: Vec<Value>,
    tunnel_via_host_ssh: Option<bool>,
    tunnel_target_host: Option<String>,
    banner_check: Option<bool>,
    timeout_ms: Option<u64>,
}

impl Probe {
    pub(super) fn valid(&self) -> bool {
        matches!(self.protocol.as_str(), "rdp" | "vnc") && !self.hostname.trim().is_empty()
    }

    pub(super) fn key(&self) -> String {
        let data = serde_json::to_vec(self).expect("serializable remote desktop probe");
        format!("probe-{}", URL_SAFE_NO_PAD.encode(digest(&SHA256, &data)))
    }

    pub(super) async fn read(
        &self,
        window: &WebviewWindow,
        output: &Channel<TerminalEvent>,
        ssh: Option<&Transport>,
        stop: &CancellationToken,
    ) -> Value {
        let port = self
            .port
            .filter(|port| *port != 0)
            .unwrap_or(if self.protocol == "rdp" { 3389 } else { 5900 });
        let through_ssh = ssh.is_some() && self.tunnel_via_host_ssh.unwrap_or(true);
        let failure = |error: String| {
            json!({ "protocol": self.protocol, "port": port,
                "reachable": false, "rttMs": null, "bannerVerified": false, "error": error, "checkedAt": now(),
                "tunnelViaHostSsh": through_ssh,
            })
        };
        let _slot = tokio::select! {
            biased;
            _ = stop.cancelled() => return failure("Connection probe cancelled".into()),
            result = SLOTS.acquire() => result.expect("the probe pool lives for the process"),
        };
        let limit = Duration::from_millis(self.timeout_ms.unwrap_or(5000).clamp(1, 30_000));
        let began = Instant::now();
        let (mut stream, _jump) = tokio::select! {
            biased;
            _ = stop.cancelled() => return failure("Connection probe cancelled".into()),
            result = timeout(limit, self.dial(window, output, ssh.filter(|_| through_ssh), port)) => match result {
                Ok(Ok(stream)) => stream,
                Ok(Err(error)) => return failure(error),
                Err(_) => return failure("Connection probe timed out".into()),
            },
        };
        let rtt_ms = u64::try_from(began.elapsed().as_millis()).unwrap_or(u64::MAX);
        let mut result = json!({ "protocol": self.protocol, "port": port,
            "reachable": true, "rttMs": rtt_ms, "bannerVerified": false, "tunnelViaHostSsh": through_ssh,
        });
        if self.banner_check.unwrap_or(true) {
            let banner = async {
                if self.protocol == "vnc" {
                    vnc(&mut *stream).await
                } else {
                    rdp(&mut *stream).await
                }
            };
            match tokio::select! {
                biased;
                _ = stop.cancelled() => return failure("Connection probe cancelled".into()),
                result = timeout(limit, banner) => result,
            } {
                Ok(Ok(detail)) => {
                    result["bannerVerified"] = json!(true);
                    result["bannerDetail"] = json!(detail);
                }
                Ok(Err(error)) => result["error"] = json!(error),
                Err(_) => result["error"] = json!("Protocol banner timed out"),
            }
        }
        result["checkedAt"] = json!(now());
        result
    }

    async fn dial(
        &self,
        window: &WebviewWindow,
        output: &Channel<TerminalEvent>,
        ssh: Option<&Transport>,
        port: u16,
    ) -> Result<(Box<dyn proxy::Stream>, Option<Arc<Transport>>), String> {
        if let Some(ssh) = ssh {
            let host = self
                .tunnel_target_host
                .as_deref()
                .filter(|host| !host.trim().is_empty())
                .unwrap_or(&self.hostname);
            return Ok((forward(ssh, host, port).await?, None));
        }
        if let Some((last, previous)) = self.jump_hosts.split_last() {
            let mut options: SshOptions = serde_json::from_value(last.clone()).map_err(message)?;
            options.session_id = format!("monitor-probe-{}", Uuid::new_v4());
            if options.username.trim().is_empty() {
                options.username = "root".into();
            }
            if options.known_hosts.is_empty() {
                options.known_hosts =
                    serde_json::from_value(json!(self.known_hosts)).map_err(message)?;
            }
            options.host_key_unattended = Some(true);
            options.jump_hosts = previous.to_vec();
            if !options.proxy.as_ref().is_some_and(proxy::Proxy::usable) {
                options.proxy.clone_from(&self.proxy);
            }
            options.validate()?;
            let jump = authenticate(window.clone(), options, output.clone(), "external").await?;
            let stream = forward(&jump, &self.hostname, port).await?;
            return Ok((stream, Some(jump)));
        }
        if let Some(proxy) = self.proxy.as_ref().filter(|proxy| proxy.usable()) {
            Ok((proxy.connect(&self.hostname, port).await?, None))
        } else {
            Ok((Box::new(proxy::direct(&self.hostname, port).await?), None))
        }
    }
}

async fn forward(ssh: &Transport, host: &str, port: u16) -> Result<Box<dyn proxy::Stream>, String> {
    let stream = ssh
        .connection
        .channel_open_direct_tcpip(proxy::unbracket(host), u32::from(port), "127.0.0.1", 0)
        .await
        .map_err(message)?
        .into_stream();
    Ok(Box::new(stream))
}

async fn vnc(stream: &mut dyn proxy::Stream) -> Result<String, String> {
    let mut banner = [0; 12];
    stream.read_exact(&mut banner).await.map_err(message)?;
    if !banner.starts_with(b"RFB ")
        || banner[7] != b'.'
        || banner[11] != b'\n'
        || !banner[4..7]
            .iter()
            .chain(&banner[8..11])
            .all(u8::is_ascii_digit)
    {
        return Err("Invalid VNC/RFB protocol banner".into());
    }
    let major = String::from_utf8_lossy(&banner[4..7])
        .parse::<u16>()
        .map_err(message)?;
    let minor = String::from_utf8_lossy(&banner[8..11])
        .parse::<u16>()
        .map_err(message)?;
    Ok(format!("RFB {major}.{minor}"))
}

async fn rdp(stream: &mut dyn proxy::Stream) -> Result<String, String> {
    // X.224 negotiation in heartbeat mode carries no identity or login data.
    let request = [3, 0, 0, 19, 14, 0xe0, 0, 0, 0, 0, 0, 1, 0, 8, 0, 3, 0, 0, 0];
    stream.write_all(&request).await.map_err(message)?;
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.map_err(message)?;
    let length = usize::from(u16::from_be_bytes([header[2], header[3]]));
    if header[0..2] != [3, 0] || !(11..=256).contains(&length) {
        return Err("Invalid RDP TPKT response".into());
    }
    let mut packet = vec![0; length - 4];
    stream.read_exact(&mut packet).await.map_err(message)?;
    if packet[1] != 0xd0 || usize::from(packet[0]) + 1 != packet.len() {
        return Err(
            "Unexpected response: server did not return an X.224 Connection Confirm".into(),
        );
    }
    match packet.get(7..) {
        Some([]) => Ok("RDP (Standard RDP Security)".into()),
        Some([kind @ (2 | 3), _, 8, 0, a, b, c, d]) => {
            let protocol = u32::from_le_bytes([*a, *b, *c, *d]);
            if *kind == 3 {
                return Err(format!("RDP negotiation failed (code {protocol})"));
            }
            let label = match protocol {
                0 => "Standard RDP Security",
                1 => "TLS",
                2 => "NLA / CredSSP",
                8 => "NLA Extended",
                _ => "Unknown security protocol",
            };
            Ok(format!("RDP ({label})"))
        }
        _ => Err("Invalid RDP negotiation response".into()),
    }
}
