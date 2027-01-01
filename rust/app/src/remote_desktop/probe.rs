use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    time::{Instant, timeout},
};
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{Config, Provider, RemoteDesktops, display, rdp};
use crate::{app_lock::AppLock, ssh::desktop::Stream, terminal::TerminalEvent};

fn x224(mode: Option<&str>, routing: Option<&str>) -> Result<Vec<u8>, String> {
    let protocols: u32 = match mode {
        Some("rdp") => 0,
        Some("tls" | "tls-legacy") => 1,
        _ => 3,
    };
    let mut packet = vec![3, 0, 0, 0, 0, 0xe0, 0, 0, 0, 0, 0];
    if let Some(routing) = routing.filter(|value| !value.trim().is_empty()) {
        let routing = routing.trim_end_matches(['\r', '\n']);
        if !routing.is_ascii()
            || routing.len() > 239
            || routing.bytes().any(|byte| byte.is_ascii_control())
        {
            return Err("Invalid RDP routing token".into());
        }
        packet.extend_from_slice(routing.as_bytes());
        packet.extend_from_slice(b"\r\n");
    }
    packet.extend_from_slice(&[1, 0, 8, 0]);
    packet.extend_from_slice(&protocols.to_le_bytes());
    let length = packet.len();
    packet[2..4].copy_from_slice(&(length as u16).to_be_bytes());
    packet[4] = u8::try_from(length - 5).map_err(display)?;
    Ok(packet)
}

fn certificate(
    leaf: &tokio_native_tls::native_tls::Certificate,
    config: &Config,
) -> Result<Value, String> {
    let mut info = rdp::certificate_info(leaf)?;
    let fingerprint = info["fingerprintSha256"].as_str().unwrap_or_default();
    let status = if config.known_cert_fingerprints.is_empty() {
        "first-seen"
    } else if config.trusts(fingerprint) {
        "trusted"
    } else {
        "changed"
    };
    info["trustStatus"] = json!(status);
    Ok(info)
}

async fn probe_rdp(
    stream: &mut Box<dyn Stream>,
    config: &Config,
    report: &mut Value,
    emit: impl Fn(&str, Option<String>),
) -> Result<(), String> {
    let packet = x224(
        config.security_mode.as_deref(),
        config.load_balance_info.as_deref(),
    )?;
    stream.write_all(&packet).await.map_err(display)?;
    let (_, version) = rdp::read_confirm(stream.as_mut()).await?;
    report["bannerVerified"] = json!(true);
    let (security, label) = match version {
        rdp::Negotiation::Failure(code) => {
            let reason = match code {
                1 => {
                    "SSL_REQUIRED_BY_SERVER: Server requires TLS/SSL security (use TLS or Auto mode)"
                }
                2 => {
                    "SSL_NOT_ALLOWED_BY_SERVER: Server does not allow TLS/SSL (try Standard RDP mode)"
                }
                3 => "SSL_CERT_NOT_ON_SERVER: Server has no TLS certificate configured",
                4 => "INCONSISTENT_FLAGS: Inconsistent RDP negotiation flags",
                5 => {
                    "HYBRID_REQUIRED_BY_SERVER: Server requires Network Level Authentication (NLA / CredSSP)"
                }
                6 => {
                    "SSL_WITH_USER_AUTH_REQUIRED_BY_SERVER: Server requires TLS with user authentication"
                }
                _ => return Err(format!("RDP negotiation failed (code {code})")),
            };
            return Err(reason.into());
        }
        rdp::Negotiation::Security(0) => ("rdp", "Standard RDP"),
        rdp::Negotiation::Security(2) => ("nla", "NLA / CredSSP"),
        rdp::Negotiation::Security(4) => ("rdstls", "RDSTLS"),
        rdp::Negotiation::Security(8) => ("nla-ext", "NLA / CredSSP Extended"),
        rdp::Negotiation::Security(_) => ("tls", "TLS"),
    };
    let detail = format!("RDP ({label})");
    emit("x224-negotiated", Some(detail.clone()));
    report["bannerDetail"] = json!(detail);
    report["rdpSecurity"] = json!(security);
    if security != "rdp" {
        emit("tls-handshake", None);
        let legacy = config.allow_legacy_tls == Some(true)
            || config.security_mode.as_deref() == Some("tls-legacy");
        let (_, leaf) = rdp::tls(stream, &config.hostname, legacy).await?;
        report["cert"] = certificate(&leaf, config)?;
    }
    Ok(())
}

fn security_name(code: u32) -> String {
    match code {
        1 => "None",
        2 => "VNCAuth",
        5 => "RA2",
        6 => "RA2ne",
        16 => "Tight",
        18 => "TLS",
        19 => "VeNCrypt",
        20 => "SASL",
        21 => "MD5",
        22 => "xvp",
        30 => "Apple ARD",
        35 => "Apple DH",
        113 => "MSLogonII",
        129 => "RA2-256",
        130 => "RA2ne-256",
        _ => return format!("Type {code}"),
    }
    .into()
}

/// Exercise the same negotiation as Test Connection, without creating a
/// desktop session, submitting credentials or persisting certificate trust.
#[cfg(test)]
#[tokio::test]
#[ignore = "Requires TERNDOCK_TEST_RDP_HOST pointing to an authorized Windows test host"]
async fn live_rdp_handshake() {
    let host = std::env::var("TERNDOCK_TEST_RDP_HOST").expect("set TERNDOCK_TEST_RDP_HOST");
    let mode = std::env::var("TERNDOCK_TEST_RDP_MODE").unwrap_or_else(|_| "auto".into());
    assert!(matches!(mode.as_str(), "auto" | "tls"));
    let config: Config = serde_json::from_value(json!({
        "protocol": "rdp", "hostname": host, "securityMode": mode,
    }))
    .unwrap();
    let mut report = json!({});
    timeout(std::time::Duration::from_secs(12), async {
        let mut socket: Box<dyn Stream> = Box::new(
            tokio::net::TcpStream::connect((host.as_str(), 3389))
                .await
                .map_err(display)?,
        );
        probe_rdp(&mut socket, &config, &mut report, |step, _| {
            println!("{step}")
        })
        .await
    })
    .await
    .expect("RDP connection test timed out")
    .expect("RDP handshake failed");
    assert_eq!(report["bannerVerified"], true);
    assert!(report["cert"]["fingerprintSha256"].is_string());
    println!("Negotiated {}, certificate received", report["rdpSecurity"]);
    if mode == "tls" {
        assert_eq!(report["rdpSecurity"], "tls");
    }
}

async fn probe_vencrypt(
    stream: &mut Box<dyn Stream>,
    config: &Config,
    report: &mut Value,
    emit: impl Fn(&str, Option<String>),
) -> Result<(), String> {
    stream.write_u8(19).await.map_err(display)?;
    let [major, minor] = stream.read_u16().await.map_err(display)?.to_be_bytes();
    if major != 0 || minor < 2 {
        return Ok(());
    }
    stream.write_u16(2).await.map_err(display)?;
    if stream.read_u8().await.map_err(display)? != 0 {
        return Ok(());
    }
    let count = stream.read_u8().await.map_err(display)?;
    if !(1..=64).contains(&count) {
        return Ok(());
    }
    let mut offered = Vec::with_capacity(usize::from(count));
    for _ in 0..count {
        offered.push(stream.read_u32().await.map_err(display)?);
    }
    let names = [
        "Plain",
        "TLSNone",
        "TLSVnc",
        "TLSPlain",
        "X509None",
        "X509Vnc",
        "X509Plain",
    ];
    if let Some(types) = report["vncSecurityTypes"].as_array_mut() {
        types.extend(offered.iter().map(|&id| {
            let label = id
                .checked_sub(256)
                .and_then(|index| names.get(index as usize))
                .map_or_else(|| id.to_string(), |name| (*name).to_owned());
            json!({ "id": id, "name": format!("VeNCrypt:{label}") })
        }));
    }
    if let Some(subtype) = [260, 261, 262].into_iter().find(|id| offered.contains(id)) {
        stream.write_u32(subtype).await.map_err(display)?;
        if stream.read_u8().await.map_err(display)? == 1 {
            emit("tls-handshake", None);
            let (_, leaf) = rdp::tls(stream, &config.hostname, false).await?;
            report["cert"] = certificate(&leaf, config)?;
        }
    }
    Ok(())
}

async fn probe_vnc(
    stream: &mut Box<dyn Stream>,
    config: &Config,
    report: &mut Value,
    emit: impl Fn(&str, Option<String>),
) -> Result<(), String> {
    let mut banner = [0; 12];
    stream.read_exact(&mut banner).await.map_err(display)?;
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
    let major = std::str::from_utf8(&banner[4..7])
        .map_err(display)?
        .parse::<u16>()
        .map_err(display)?;
    let minor = std::str::from_utf8(&banner[8..11])
        .map_err(display)?
        .parse::<u16>()
        .map_err(display)?;
    let version = String::from_utf8_lossy(&banner[..11]);
    report["bannerVerified"] = json!(true);
    report["bannerDetail"] = json!(format!("RFB {major}.{minor}"));
    report["rfbVersion"] = json!(version);
    emit("rfb-banner", Some(version.into_owned()));
    let minor = if major < 3 || major == 3 && minor < 7 {
        3
    } else if major == 3 && minor == 7 {
        7
    } else {
        8
    };
    stream
        .write_all(format!("RFB 003.00{minor}\n").as_bytes())
        .await
        .map_err(display)?;
    let types = if minor < 7 {
        let code = stream.read_u32().await.map_err(display)?;
        if code == 0 { Vec::new() } else { vec![code] }
    } else {
        let count = stream.read_u8().await.map_err(display)?;
        let mut bytes = vec![0; usize::from(count)];
        stream.read_exact(&mut bytes).await.map_err(display)?;
        bytes.into_iter().map(u32::from).collect()
    };
    if types.is_empty() {
        let reason = timeout(std::time::Duration::from_secs(2), async {
            let length = stream.read_u32().await?.min(4096) as usize;
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).await?;
            Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).trim().to_owned())
        })
        .await
        .ok()
        .and_then(Result::ok)
        .filter(|reason| !reason.is_empty());
        return Err(reason.unwrap_or_else(|| "Server rejected connection".into()));
    }
    let names: Vec<_> = types.iter().map(|&code| security_name(code)).collect();
    emit("rfb-security", Some(names.join(", ")));
    report["vncSecurityTypes"] = json!(
        types
            .iter()
            .zip(names)
            .map(|(id, name)| json!({"id": id, "name": name}))
            .collect::<Vec<_>>()
    );
    if minor >= 7 && types.contains(&19) {
        // Preserve the advertised security types if optional certificate inspection fails.
        let _ = timeout(
            std::time::Duration::from_secs(4),
            probe_vencrypt(stream, config, report, emit),
        )
        .await;
    }
    Ok(())
}

#[tauri::command]
pub async fn test_remote_desktop(
    window: WebviewWindow,
    mut config: Config,
    output: Channel<TerminalEvent>,
) -> Value {
    config.protocol.make_ascii_lowercase();
    let port = config.port();
    config.hostname = config.hostname.trim().to_owned();
    let id = config
        .session_id
        .take()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    let mut report = json!({
        "ok": false, "reachable": false, "protocol": config.protocol, "host": config.hostname, "port": port,
        "rttMs": null, "bannerVerified": false, "checkedAt": chrono::Utc::now().timestamp_millis(),
    });
    if let Err(error) = window.state::<AppLock>().require_unlocked() {
        report["error"] = json!(error);
        return report;
    }
    let Some(provider) =
        Provider::resolve(&config.protocol).filter(|_| !config.hostname.is_empty())
    else {
        report["error"] = json!("Remote desktop probe requires an RDP or VNC hostname");
        return report;
    };
    let state = window.state::<RemoteDesktops>();
    let key = (window.label().to_owned(), id.clone());
    let stop = Arc::new(CancellationToken::new());
    if let Some(previous) = state
        .1
        .lock()
        .unwrap()
        .insert(key.clone(), Arc::clone(&stop))
    {
        previous.cancel();
    }
    let hops = config.route.hops() + 1;
    let emit = |status: &str, detail: Option<String>| {
        let _ = output.send(TerminalEvent::ChainProgress {
            request: json!({ "sessionId": id, "status": status, "hop": hops, "total": hops, "label": config.hostname, "error": detail }),
        });
    };
    let check = async {
        let limit = config.handshake_timeout();
        let began = Instant::now();
        emit("connecting", None);
        let mut upstream = timeout(
            limit,
            config
                .route
                .dial(&window, &output, &id, &config.hostname, port),
        )
        .await
        .map_err(|_| "Remote desktop connection timed out")??;
        let rtt = began.elapsed().as_millis() as u64;
        report["reachable"] = json!(true);
        report["rttMs"] = json!(rtt);
        emit("tcp-connected", Some(format!("{rtt} ms")));
        if config.banner_check != Some(false) {
            let banner = async {
                match provider {
                    Provider::Rdp => {
                        probe_rdp(&mut upstream.stream, &config, &mut report, emit).await
                    }
                    Provider::Vnc => {
                        probe_vnc(&mut upstream.stream, &config, &mut report, emit).await
                    }
                }
            };
            timeout(limit, banner)
                .await
                .map_err(|_| "Remote desktop protocol handshake timed out")??;
        }
        Ok::<_, String>(())
    };
    let result = tokio::select! {
        biased;
        _ = stop.cancelled() => Err("Connection probe cancelled".into()),
        result = check => result,
    };
    let mut probes = state.1.lock().unwrap();
    if probes
        .get(&key)
        .is_some_and(|current| Arc::ptr_eq(current, &stop))
    {
        probes.remove(&key);
        crate::ssh::desktop::cancel_prompts(&window, &id);
    }
    drop(probes);
    match result {
        Ok(()) => {
            report["ok"] = json!(true);
            emit("probe-complete", None);
        }
        Err(error) => report["error"] = json!(error),
    }
    report["checkedAt"] = json!(chrono::Utc::now().timestamp_millis());
    report
}

#[tauri::command]
pub fn cancel_remote_desktop_test(window: WebviewWindow, session_id: String) -> Value {
    let state = window.state::<RemoteDesktops>();
    let cancelled = state
        .1
        .lock()
        .unwrap()
        .get(&(window.label().to_owned(), session_id))
        .is_some_and(|stop| {
            stop.cancel();
            true
        });
    json!({"ok": cancelled})
}
