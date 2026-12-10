use std::time::Duration;

use serde_json::json;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    sync::mpsc,
    time::timeout,
};
use vnc_core::{
    ConnectOptions, Credentials, SecurityType,
    proto::{self, ProtocolVersion, ServerInit},
    security::{self, CredentialSource, ProtocolVersionInfo, TrustAsk, VeNCryptSubtype},
};
use vnc_transport::BoxedStream;

use super::super::{Session, display, rdp};

pub(super) struct Connected {
    pub stream: BoxedStream,
    pub info: ServerInit,
    pub security: u32,
    pub security_name: String,
}

fn security_name(kind: SecurityType) -> &'static str {
    match kind {
        SecurityType::None => "None",
        SecurityType::VncAuth => "VNC Authentication",
        SecurityType::Tight => "Tight",
        SecurityType::Ra2 => "RA2",
        SecurityType::Ra2ne => "RA2ne",
        SecurityType::Ra2_256 => "RA2-256",
        SecurityType::Ra2ne256 => "RA2ne-256",
        SecurityType::AppleDh => "ARD",
        SecurityType::MsLogonII => "MSLogonII",
        _ => "VNC",
    }
}

async fn reason(stream: &mut BoxedStream, fallback: &str) -> String {
    timeout(Duration::from_secs(2), async {
        let len = (stream.read_u32().await? as usize).min(65536);
        let mut bytes = vec![0; len];
        stream.read_exact(&mut bytes).await?;
        Ok::<_, std::io::Error>(String::from_utf8_lossy(&bytes).trim().to_owned())
    })
    .await
    .ok()
    .and_then(Result::ok)
    .filter(|text| !text.is_empty())
    .unwrap_or_else(|| fallback.to_owned())
}

async fn offered(stream: &mut BoxedStream, version: ProtocolVersion) -> Result<Vec<u8>, String> {
    if version == ProtocolVersion::V3_3 {
        let kind = stream.read_u32().await.map_err(display)?;
        if kind == 0 {
            return Err(reason(stream, "VNC server rejected the connection").await);
        }
        return Ok(vec![u8::try_from(kind).map_err(display)?]);
    }
    let count = stream.read_u8().await.map_err(display)?;
    if count == 0 {
        return Err(reason(stream, "VNC server offered no supported authentication").await);
    }
    let mut kinds = vec![0; usize::from(count)];
    stream.read_exact(&mut kinds).await.map_err(display)?;
    kinds.retain(|kind| matches!(kind, 1 | 2 | 5 | 6 | 16 | 19 | 30 | 113 | 129 | 130));
    Ok(kinds)
}

async fn vencrypt(
    mut stream: BoxedStream,
    version: ProtocolVersion,
    options: &ConnectOptions,
    session: &Session,
) -> Result<(BoxedStream, u32, String), String> {
    let minor = if version != ProtocolVersion::V3_3 {
        stream.write_u8(19).await.map_err(display)?;
        stream.flush().await.map_err(display)?;
        let [major, minor] = stream.read_u16().await.map_err(display)?.to_be_bytes();
        if major != 0 || minor < 1 {
            return Err("VNC server offered an unsupported VeNCrypt version".into());
        }
        minor.min(2)
    } else {
        return Err("VeNCrypt requires RFB 3.7 or newer".into());
    };
    stream.write_u16(u16::from(minor)).await.map_err(display)?;
    stream.flush().await.map_err(display)?;
    if stream.read_u8().await.map_err(display)? != 0 {
        return Err("VNC server rejected the VeNCrypt version".into());
    }
    let size = usize::from(stream.read_u8().await.map_err(display)?);
    let four_byte = minor >= 2;
    let mut raw = vec![0; size * if four_byte { 4 } else { 1 }];
    stream.read_exact(&mut raw).await.map_err(display)?;
    let choices = security::vencrypt::parse_subtypes(&raw, four_byte);
    let subtype = security::vencrypt::select_subtype(&choices, options).map_err(display)?;
    if four_byte {
        stream.write_u32(subtype.to_u32()).await.map_err(display)?;
    } else {
        stream.write_u8(subtype.to_u8()).await.map_err(display)?;
    }
    stream.flush().await.map_err(display)?;
    if subtype.uses_tls() {
        if stream.read_u8().await.map_err(display)? != 1 || !subtype.uses_x509() {
            return Err("VNC server refused the verified TLS connection".into());
        }
        let upgrade = timeout(
            session.config.handshake_timeout(),
            rdp::tls(stream, &session.config.hostname, false),
        )
        .await
        .map_err(|_| "VNC TLS handshake timed out")??;
        let (tls, leaf) = upgrade;
        session
            .verify_certificate(rdp::certificate_info(&leaf)?)
            .await?;
        stream = Box::pin(tls);
    }
    let credentials = &options.credentials;
    match subtype {
        VeNCryptSubtype::X509Vnc => {
            let password = credentials
                .password
                .as_deref()
                .ok_or("VNC password required")?;
            let mut challenge = [0; 16];
            stream.read_exact(&mut challenge).await.map_err(display)?;
            let answer = security::vnc_auth::respond_to_challenge(password, &challenge);
            stream.write_all(&answer).await.map_err(display)?;
        }
        VeNCryptSubtype::Plain | VeNCryptSubtype::X509Plain => {
            let username = credentials
                .username
                .as_deref()
                .ok_or("VNC username required")?;
            let password = credentials
                .password
                .as_deref()
                .ok_or("VNC password required")?;
            stream
                .write_u32(u32::try_from(username.len()).map_err(display)?)
                .await
                .map_err(display)?;
            stream
                .write_u32(u32::try_from(password.len()).map_err(display)?)
                .await
                .map_err(display)?;
            stream
                .write_all(username.as_bytes())
                .await
                .map_err(display)?;
            stream
                .write_all(password.as_bytes())
                .await
                .map_err(display)?;
        }
        VeNCryptSubtype::X509None => {}
        _ => return Err("VNC server requested an unsupported VeNCrypt subtype".into()),
    }
    stream.flush().await.map_err(display)?;
    if stream.read_u32().await.map_err(display)? != 0 {
        return Err(reason(&mut stream, "VNC authentication failed").await);
    }
    Ok((stream, subtype.to_u32(), subtype.method_name()))
}

pub(super) async fn connect(
    stream: Box<dyn crate::ssh::desktop::Stream>,
    session: &Session,
) -> Result<Connected, String> {
    let mut stream: BoxedStream = Box::pin(stream);
    let version = proto::negotiate(&mut stream).await.map_err(display)?;
    let kinds = offered(&mut stream, version.version).await?;
    let config = &session.config;
    let mut options = ConnectOptions::vnc(&config.hostname, config.port());
    options.credentials = Credentials {
        username: config.username.clone().filter(|name| !name.is_empty()),
        password: config.password.clone(),
        domain: None,
    };
    let vnc = options.vnc_mut();
    vnc.allow_insecure = true;
    vnc.shared = config.shared.unwrap_or(true);
    let chosen = security::select_security_type(&kinds, &options).map_err(display)?;
    let (mut stream, security, security_name) = if chosen == SecurityType::VeNCrypt {
        vencrypt(stream, version.version, &options, session).await?
    } else {
        let (prompts, mut pending) = mpsc::channel::<TrustAsk>(1);
        let credentials = CredentialSource::none().with_trust_prompt(&prompts);
        let negotiated = ProtocolVersionInfo {
            major: 3,
            minor: version.version.minor() as u8,
            is_apple: version.is_apple_screen_sharing,
        };
        let handshake =
            security::authenticate_full(stream, negotiated, &kinds, &options, &credentials);
        tokio::pin!(handshake);
        let accepted = loop {
            tokio::select! {
                result = &mut handshake => break result.map_err(display)?,
                Some(TrustAsk { fingerprint, subject, reply, .. }) = pending.recv() => {
                    let info = json!({"fingerprintSha256": fingerprint, "subject": subject, "issuer": "",
                        "validFrom": "", "validTo": "", "serialNumber": "", "subjectAltName": ""});
                    let trust = session.verify_certificate(info).await;
                    let _ = reply.send(trust.is_ok());
                    trust?;
                }
            }
        };
        (
            accepted.stream,
            u32::from(accepted.security.to_wire()),
            security_name(accepted.security).into(),
        )
    };
    proto::write_client_init(&mut stream, config.shared.unwrap_or(true))
        .await
        .map_err(display)?;
    stream.flush().await.map_err(display)?;
    let info = proto::read_server_init(&mut stream)
        .await
        .map_err(display)?;
    if chosen == SecurityType::Tight {
        proto::read_tight_server_capabilities(&mut stream)
            .await
            .map_err(display)?;
    }
    Ok(Connected {
        stream,
        info,
        security,
        security_name,
    })
}
