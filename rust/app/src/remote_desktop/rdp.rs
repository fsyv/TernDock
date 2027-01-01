use std::{net::IpAddr, time::Duration};

use futures_util::{SinkExt, StreamExt};
use ironrdp_rdcleanpath::{
    DNS_RESOLUTION_FAILED_ERROR_CODE, NEGOTIATION_ERROR_CODE, RDCleanPathErr, RDCleanPathPdu,
    TARGET_UNREACHABLE_ERROR_CODE, TLS_HANDSHAKE_FAILED_ERROR_CODE, VERSION_1,
};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::mpsc,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use tokio_native_tls::{
    TlsConnector,
    native_tls::{self, Protocol},
};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use x509_parser::prelude::{GeneralName, parse_x509_certificate};

use super::{Session, Socket, display};
use crate::ssh::desktop::Stream;

async fn send(ws: &mut Socket, response: RDCleanPathPdu) -> Result<(), String> {
    let bytes = response.to_der().map_err(display)?;
    ws.send(Message::Binary(bytes.into()))
        .await
        .map_err(display)
}

async fn fail(ws: &mut Socket, code: u16, tls_alert_code: Option<u8>, error: String) -> String {
    let _ = send(
        ws,
        RDCleanPathPdu {
            version: VERSION_1,
            error: Some(RDCleanPathErr {
                error_code: code,
                http_status_code: None,
                wsa_last_error: None,
                tls_alert_code,
            }),
            ..Default::default()
        },
    )
    .await;
    error
}

fn preconnection(payload: &str) -> Result<Vec<u8>, String> {
    let units: Vec<_> = payload.encode_utf16().chain(std::iter::once(0)).collect();
    let size = u16::try_from(units.len())
        .map_err(|_| "RDP preconnection payload exceeds protocol length")?;
    let mut header = vec![0; 18];
    header[..4].copy_from_slice(&(18 + u32::from(size) * 2).to_le_bytes());
    header[8..12].copy_from_slice(&2u32.to_le_bytes());
    header[16..18].copy_from_slice(&size.to_le_bytes());
    header.extend(units.into_iter().flat_map(u16::to_le_bytes));
    Ok(header)
}

pub(super) async fn read_confirm(
    stream: &mut dyn Stream,
) -> Result<(Vec<u8>, Negotiation), String> {
    let mut header = [0; 4];
    stream.read_exact(&mut header).await.map_err(display)?;
    let length = u16::from_be_bytes([header[2], header[3]]) as usize;
    if header[..2] != [3, 0] || !(11..=260).contains(&length) {
        return Err("Invalid RDP TPKT response".into());
    }
    let mut packet = vec![0; length];
    packet[..4].copy_from_slice(&header);
    stream.read_exact(&mut packet[4..]).await.map_err(display)?;
    if packet[5] & 0xf0 != 0xd0 || usize::from(packet[4]) + 5 != length {
        return Err("Expected X.224 Connection Confirm".into());
    }
    let negotiation = match packet.get(11..) {
        Some([]) => Negotiation::Security(0),
        Some([kind @ (2 | 3), _, 8, 0, a, b, c, d, ..]) => {
            let value = u32::from_le_bytes([*a, *b, *c, *d]);
            if *kind == 3 {
                Negotiation::Failure(value)
            } else {
                Negotiation::Security(value)
            }
        }
        _ => return Err("Invalid RDP negotiation response".into()),
    };
    Ok((packet, negotiation))
}

#[derive(Clone, Copy)]
pub(super) enum Negotiation {
    Security(u32),
    Failure(u32),
}

pub(super) async fn tls<S: Stream>(
    stream: S,
    hostname: &str,
    legacy: bool,
) -> Result<(tokio_native_tls::TlsStream<S>, native_tls::Certificate), String> {
    let hostname = hostname.trim_start_matches('[').trim_end_matches(']');
    let mut builder = native_tls::TlsConnector::builder();
    builder
        .min_protocol_version(Some(if legacy {
            Protocol::Tlsv10
        } else {
            Protocol::Tlsv12
        }))
        // Verify the certificate fingerprint through the application's trust dialog
        // before any RDP application bytes can be exchanged.
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .use_sni(hostname.parse::<IpAddr>().is_err());
    let connector = TlsConnector::from(builder.build().map_err(display)?);
    let tls = connector.connect(hostname, stream).await.map_err(display)?;
    let certificate = tls
        .get_ref()
        .peer_certificate()
        .map_err(display)?
        .ok_or("RDP server did not present an X.509 certificate")?;
    Ok((tls, certificate))
}

pub(super) fn certificate_info(leaf: &native_tls::Certificate) -> Result<Value, String> {
    let der = leaf.to_der().map_err(display)?;
    let fingerprint = digest(&SHA256, &der)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let (_, certificate) = parse_x509_certificate(&der).map_err(display)?;
    let timestamp = |value| {
        chrono::DateTime::from_timestamp(value, 0)
            .map(|time| time.format("%b %e %H:%M:%S %Y GMT").to_string())
            .unwrap_or_default()
    };
    let mut names = Vec::new();
    if let Ok(Some(extension)) = certificate.subject_alternative_name() {
        for entry in &extension.value.general_names {
            match entry {
                GeneralName::DNSName(value) => names.push(format!("DNS:{value}")),
                GeneralName::RFC822Name(value) => names.push(format!("email:{value}")),
                GeneralName::URI(value) => names.push(format!("URI:{value}")),
                GeneralName::IPAddress(bytes) => {
                    let addr = match bytes.len() {
                        4 => IpAddr::from(<[u8; 4]>::try_from(*bytes).unwrap()),
                        16 => IpAddr::from(<[u8; 16]>::try_from(*bytes).unwrap()),
                        _ => continue,
                    };
                    names.push(format!("IP Address:{addr}"));
                }
                _ => {}
            }
        }
    }
    Ok(json!({
        "fingerprintSha256": fingerprint,
        "subject": certificate.subject().to_string(),
        "issuer": certificate.issuer().to_string(),
        "validFrom": timestamp(certificate.validity().not_before.timestamp()),
        "validTo": timestamp(certificate.validity().not_after.timestamp()),
        "serialNumber": certificate.raw_serial_as_string().replace(':', "").to_ascii_uppercase(),
        "subjectAltName": names.join(", "),
    }))
}

pub(super) async fn run(ws: &mut Socket, session: &Session) -> Result<(), String> {
    let config = &session.config;
    let limit = config.handshake_timeout();
    let message = timeout(limit, ws.next())
        .await
        .map_err(|_| "Timed out waiting for RDP client")?;
    let Some(Ok(Message::Binary(bytes))) = message else {
        return Err("RDP client disconnected before negotiation".into());
    };
    let request = match RDCleanPathPdu::from_der(&bytes) {
        Ok(request) if request.version == VERSION_1 && request.error.is_none() => request,
        _ => {
            return Err(fail(
                ws,
                NEGOTIATION_ERROR_CODE,
                None,
                "Invalid RDCleanPath request".into(),
            )
            .await);
        }
    };
    // The renderer's PDU carries its display destination. The native session
    // always dials the host bound to this ticket when the user opened it.
    session.status("dialing", None);
    let began = Instant::now();
    let mut dialed = match timeout(
        limit,
        config.route.dial(
            &session.window,
            &session.output,
            &session.id,
            &config.hostname,
            config.port(),
        ),
    )
    .await
    {
        Ok(Ok(dialed)) => dialed,
        result => {
            let error = match result {
                Ok(Err(error)) => error,
                _ => "Remote desktop dial timed out".into(),
            };
            let code = if error.contains("lookup address") || error.contains("No such host") {
                DNS_RESOLUTION_FAILED_ERROR_CODE
            } else {
                TARGET_UNREACHABLE_ERROR_CODE
            };
            return Err(fail(ws, code, None, error).await);
        }
    };
    let dial_time = began.elapsed();
    session.status("negotiating", None);
    let mut reply = None;
    let (negotiate, first_rtt) = if let Some(packet) = request.x224_connection_pdu {
        let negotiate = async {
            let packet = packet.as_bytes();
            if !packet.starts_with(&[3, 0])
                || packet.get(5).is_none_or(|tag| *tag & 0xf0 != 0xe0)
                || packet
                    .get(2..4)
                    .map(|len| u16::from_be_bytes([len[0], len[1]]) as usize)
                    != Some(packet.len())
            {
                return Err("Invalid X.224 Connection Request".into());
            }
            if let Some(blob) = request.preconnection_blob.filter(|blob| !blob.is_empty()) {
                dialed
                    .stream
                    .write_all(blob.as_bytes())
                    .await
                    .map_err(display)?;
            }
            let began = Instant::now();
            dialed.stream.write_all(packet).await.map_err(display)?;
            let (confirm, negotiation) = read_confirm(dialed.stream.as_mut()).await?;
            Ok((confirm, negotiation, began.elapsed()))
        };
        match timeout(limit, negotiate).await {
            Ok(Ok((confirm, negotiation, rtt))) => {
                reply = Some(confirm);
                (negotiation, rtt)
            }
            failure => {
                let error = failure
                    .ok()
                    .and_then(Result::err)
                    .unwrap_or_else(|| "RDP negotiation timed out".into());
                return Err(fail(ws, NEGOTIATION_ERROR_CODE, None, error).await);
            }
        }
    } else if let Some(blob) = request.preconnection_blob.filter(|blob| !blob.is_empty()) {
        let pcb = preconnection(&blob)?;
        timeout(limit, dialed.stream.write_all(&pcb))
            .await
            .map_err(|_| "RDP preconnection write timed out")?
            .map_err(display)?;
        (Negotiation::Security(1), dial_time)
    } else {
        return Err(fail(
            ws,
            NEGOTIATION_ERROR_CODE,
            None,
            "Missing X.224 request or preconnection payload".into(),
        )
        .await);
    };
    if let Negotiation::Failure(code) = negotiate {
        send(
            ws,
            RDCleanPathPdu::new_response(dialed.address.clone(), reply.unwrap_or_default(), [])
                .map_err(display)?,
        )
        .await?;
        return Err(format!("RDP negotiation failed (code {code})"));
    }
    if config.security_mode.as_deref() == Some("tls")
        && !matches!(negotiate, Negotiation::Security(1))
    {
        return Err(fail(
            ws,
            NEGOTIATION_ERROR_CODE,
            None,
            "Server did not select the requested TLS security mode".into(),
        )
        .await);
    }
    let mut chain = Vec::new();
    let mut remote: Box<dyn Stream + '_> = if matches!(negotiate, Negotiation::Security(0)) {
        Box::new(dialed.stream.as_mut())
    } else {
        session.status("tls-handshake", None);
        let legacy = config.allow_legacy_tls == Some(true)
            || config.security_mode.as_deref() == Some("tls-legacy");
        let upgrade = timeout(limit, tls(&mut dialed.stream, &config.hostname, legacy)).await;
        let (stream, leaf) = match upgrade {
            Ok(Ok(result)) => result,
            error => {
                let error = error
                    .ok()
                    .and_then(Result::err)
                    .unwrap_or_else(|| "RDP TLS handshake timed out".into());
                return Err(fail(ws, TLS_HANDSHAKE_FAILED_ERROR_CODE, None, error).await);
            }
        };
        let info = match certificate_info(&leaf) {
            Ok(info) => info,
            Err(error) => {
                return Err(fail(ws, TLS_HANDSHAKE_FAILED_ERROR_CODE, Some(41), error).await);
            }
        };
        let decision = session.verify_certificate(info);
        tokio::pin!(decision);
        let trust = loop {
            tokio::select! {
                result = &mut decision => break result,
                frame = ws.next() => match frame {
                    Some(Ok(Message::Ping(_))) => { ws.flush().await.map_err(display)?; }
                    Some(Ok(Message::Pong(_))) => {}
                    _ => return Err("RDP client disconnected before certificate verification".into()),
                }
            }
        };
        if let Err(error) = trust {
            return Err(fail(ws, TLS_HANDSHAKE_FAILED_ERROR_CODE, Some(42), error).await);
        }
        chain.push(leaf.to_der().map_err(display)?);
        #[cfg(windows)]
        chain.extend(leaf.peer_issuers_der(15));
        Box::new(stream)
    };
    let response = if let Some(reply) = reply {
        RDCleanPathPdu::new_response(dialed.address.clone(), reply, chain)
    } else {
        RDCleanPathPdu::new_vmconnect_response(dialed.address.clone(), chain)
    }
    .map_err(display)?;
    send(ws, response).await?;
    session.status("relaying", None);
    let (latency, mut updates) = mpsc::channel(1);
    tokio::select! {
        result = relay(ws, remote.as_mut(), session, first_rtt, &mut updates) => result,
        () = measure_direct_rtt(session, latency, Duration::from_secs(4)) => Ok(()),
    }
}

pub(super) async fn measure_direct_rtt(
    session: &Session,
    samples: mpsc::Sender<f64>,
    period: Duration,
) {
    if !session.config.route.direct() {
        std::future::pending::<()>().await;
    }
    let mut interval = interval(period);
    interval.tick().await;
    let host = session
        .config
        .hostname
        .trim_start_matches('[')
        .trim_end_matches(']');
    loop {
        interval.tick().await;
        let began = Instant::now();
        if matches!(
            timeout(
                Duration::from_secs(3),
                TcpStream::connect((host, session.config.port()))
            )
            .await,
            Ok(Ok(_))
        ) {
            let _ = samples.try_send(began.elapsed().as_secs_f64() * 1000.0);
        }
    }
}

#[derive(Default)]
pub(super) struct Traffic {
    pub total: u64,
    since_sample: u64,
    pub rate: f64,
}

impl Traffic {
    pub(super) fn add(&mut self, bytes: usize) {
        self.total += bytes as u64;
        self.since_sample += bytes as u64;
    }

    pub(super) fn sample(&mut self, elapsed: f64, weight: f64) {
        let measured = std::mem::take(&mut self.since_sample) as f64 / elapsed;
        self.rate = self.rate * (1.0 - weight) + measured * weight;
    }
}

async fn relay(
    ws: &mut Socket,
    stream: &mut dyn Stream,
    session: &Session,
    initial_rtt: Duration,
    samples: &mut mpsc::Receiver<f64>,
) -> Result<(), String> {
    let mut rx = Traffic::default();
    let mut tx = Traffic::default();
    let mut rtt = initial_rtt.as_secs_f64() * 1000.0;
    let mut awaiting_reply: Option<Instant> = None;
    let mut previous = Instant::now();
    let mut first = true;
    let mut timer = interval(Duration::from_millis(1500));
    timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut data = [0; 64 * 1024];
    let tunneled = !session.config.route.direct();
    loop {
        tokio::select! {
            incoming = ws.next() => match incoming {
                Some(Ok(Message::Binary(bytes))) => {
                    tx.add(bytes.len());
                    if tunneled { awaiting_reply.get_or_insert_with(Instant::now); }
                    stream.write_all(&bytes).await.map_err(display)?;
                    stream.flush().await.map_err(display)?;
                }
                Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(display)?,
                Some(Ok(Message::Close(_)) | Err(WsError::ConnectionClosed | WsError::AlreadyClosed)) | None => return Ok(()),
                Some(Err(error)) => return Err(display(error)),
                Some(Ok(_)) => {}
            },
            received = stream.read(&mut data) => {
                let count = received.map_err(display)?;
                if count == 0 { return Ok(()); }
                rx.add(count);
                if let Some(began) = awaiting_reply.take().filter(|began| began.elapsed() <= Duration::from_secs(5)) {
                    rtt = rtt * 0.7 + began.elapsed().as_secs_f64() * 300.0;
                }
                ws.send(Message::Binary(data[..count].to_vec().into())).await.map_err(display)?;
            }
            Some(latency) = samples.recv() => rtt = rtt * 0.6 + latency * 0.4,
            _ = timer.tick() => {
                let elapsed = previous.elapsed().as_secs_f64().max(0.05);
                previous = Instant::now();
                let weight = if first { 1.0 } else { 0.6 };
                first = false;
                rx.sample(elapsed, weight);
                tx.sample(elapsed, weight);
                session.emit("netcatty:remote-desktop:stats", json!({
                    "protocol": "rdp", "rttMs": rtt.round() as u64,
                    "rxBps": rx.rate.round() as u64, "txBps": tx.rate.round() as u64,
                    "totalRxBytes": rx.total, "totalTxBytes": tx.total, "ts": chrono::Utc::now().timestamp_millis(),
                }));
            }
        }
    }
}
