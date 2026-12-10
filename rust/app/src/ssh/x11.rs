use std::{sync::Arc, time::Duration};

use russh::{
    Channel, ChannelMsg,
    client::{self, ChannelOpenHandle},
};
use subtle::ConstantTimeEq;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::timeout;
use tokio_util::sync::{CancellationToken, DropGuard};

use super::{SshOptions, message};

const PROTOCOL: &str = "MIT-MAGIC-COOKIE-1";

pub(super) struct Display {
    endpoint: (String, u16),
    fake: [u8; 16],
    authority: Option<[u8; 16]>,
    slots: Arc<Semaphore>,
    active: std::sync::atomic::AtomicBool,
    closing: CancellationToken,
}

impl Display {
    pub(super) async fn from_options(options: &SshOptions) -> Result<Option<Arc<Self>>, String> {
        if !options.x11_requested() {
            return Ok(None);
        }
        let raw = options
            .extra
            .get("x11Display")
            .and_then(serde_json::Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
            .or_else(|| std::env::var("DISPLAY").ok())
            .unwrap_or_default();
        let display = match raw.trim() {
            "" | ":" => ":0",
            display => display,
        };
        let (host, port) = display_endpoint(display)?;
        let number = if port >= 6000 { port - 6000 } else { port };
        let authority = local_authority(display, number).await;
        let fake = ring::rand::generate::<[u8; 16]>(&ring::rand::SystemRandom::new())
            .map_err(|_| "Could not generate X11 authorization")?
            .expose();
        Ok(Some(Arc::new(Self {
            endpoint: (host, port),
            fake,
            authority,
            slots: Arc::new(Semaphore::new(16)),
            active: std::sync::atomic::AtomicBool::new(false),
            closing: CancellationToken::new(),
        })))
    }

    pub(super) async fn request(&self, channel: &mut Channel<client::Msg>) -> Result<(), String> {
        let cookie: String = self.fake.iter().map(|byte| format!("{byte:02x}")).collect();
        channel
            .request_x11(true, false, PROTOCOL, cookie, 0)
            .await
            .map_err(message)?;
        if !matches!(channel.wait().await, Some(ChannelMsg::Success)) {
            return Err("Could not enable X11 forwarding. Check that the SSH server allows X11 forwarding and has xauth installed.".into());
        }
        self.active
            .store(true, std::sync::atomic::Ordering::Release);
        Ok(())
    }

    pub(super) fn guard(&self) -> DropGuard {
        self.closing.clone().drop_guard()
    }

    pub(super) async fn incoming(
        self: Arc<Self>,
        channel: Channel<client::Msg>,
        reply: ChannelOpenHandle,
    ) {
        if !self.active.load(std::sync::atomic::Ordering::Acquire) || self.closing.is_cancelled() {
            return;
        }
        let Ok(slot) = Arc::clone(&self.slots).try_acquire_owned() else {
            return;
        };
        reply.accept().await;
        tokio::spawn(async move {
            let _slot = slot;
            let mut remote = channel.into_stream();
            let forward = async {
                let mut setup = timeout(
                    Duration::from_secs(5),
                    read_setup(&mut remote, &self.fake, self.authority.as_ref()),
                )
                .await
                .map_err(std::io::Error::other)??;
                let mut local = timeout(
                    Duration::from_secs(5),
                    TcpStream::connect((&*self.endpoint.0, self.endpoint.1)),
                )
                .await
                .map_err(std::io::Error::other)??;
                local.write_all(&setup).await?;
                setup.fill(0);
                tokio::io::copy_bidirectional(&mut local, &mut remote).await
            };
            tokio::select! { _ = self.closing.cancelled() => {}, _ = forward => {} }
        });
    }
}

fn display_endpoint(display: &str) -> Result<(String, u16), String> {
    let (host, port) = match display.rsplit_once(':') {
        Some((host, suffix)) => {
            let (number, screen) = suffix.split_once('.').unwrap_or((suffix, "0"));
            match (number.parse::<u16>(), screen.parse::<u16>()) {
                (Ok(number), Ok(_)) => (host, if number < 100 { 6000 + number } else { number }),
                _ => (display, 6000),
            }
        }
        None => (display, 6000),
    };
    let host = if host.is_empty() { "localhost" } else { host };
    if host.contains(['/', '\\', '\0']) {
        return Err("Windows X11 forwarding requires a TCP display".into());
    }
    Ok((super::proxy::unbracket(host).to_owned(), port))
}

async fn local_authority(display: &str, number: u16) -> Option<[u8; 16]> {
    let mut command = tokio::process::Command::new("xauth");
    command
        .arg("list")
        .env("DISPLAY", display)
        .kill_on_drop(true)
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    #[cfg(windows)]
    command.creation_flags(0x0800_0000);
    let output = timeout(Duration::from_secs(2), command.output())
        .await
        .ok()?
        .ok()?;
    let text = std::str::from_utf8(&output.stdout).ok()?;
    text.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let (_, target) = fields.next()?.rsplit_once(':')?;
        let value: u16 = target.split('.').next()?.parse().ok()?;
        if value != number || fields.next()? != PROTOCOL {
            return None;
        }
        let mut cookie = [0; 16];
        let hex = fields.next()?.as_bytes();
        if hex.len() != 32 {
            return None;
        }
        for (index, pair) in hex.as_chunks::<2>().0.iter().enumerate() {
            cookie[index] = u16::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()? as u8;
        }
        Some(cookie)
    })
}

async fn read_setup<R: tokio::io::AsyncRead + Unpin>(
    remote: &mut R,
    fake: &[u8; 16],
    authority: Option<&[u8; 16]>,
) -> std::io::Result<Vec<u8>> {
    let invalid = || {
        std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "X11 authorization failed",
        )
    };
    let mut header = [0; 12];
    remote.read_exact(&mut header).await?;
    let number = match header[0] {
        b'l' => u16::from_le_bytes,
        b'B' => u16::from_be_bytes,
        _ => return Err(invalid()),
    };
    let protocol = usize::from(number([header[6], header[7]]));
    if protocol != PROTOCOL.len() || number([header[8], header[9]]) != 16 {
        return Err(invalid());
    }
    let offset = 12 + protocol.next_multiple_of(4);
    let mut setup = vec![0; offset + 16];
    setup[..12].copy_from_slice(&header);
    remote.read_exact(&mut setup[12..]).await?;
    if &setup[12..12 + protocol] != PROTOCOL.as_bytes() || !bool::from(setup[offset..].ct_eq(fake))
    {
        return Err(invalid());
    }
    if let Some(authority) = authority {
        setup[offset..].copy_from_slice(authority);
    }
    Ok(setup)
}
