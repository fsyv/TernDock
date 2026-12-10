use std::{future::Future, str, time::Duration};

use russh::{Channel, ChannelMsg, client};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::time::timeout;

use crate::ssh::{Transport, exec, message};

const IDLE: Duration = Duration::from_secs(120);
const LINE_LIMIT: usize = 16 * 1024;

struct Peer {
    channel: Channel<client::Msg>,
    pending: Vec<u8>,
    offset: usize,
    stderr: Vec<u8>,
    status: Option<u32>,
}

impl Peer {
    async fn open(transport: &Transport, command: String) -> Result<Self, String> {
        Ok(Self {
            channel: exec::open(transport, command).await?,
            pending: Vec::new(),
            offset: 0,
            stderr: Vec::new(),
            status: None,
        })
    }

    async fn fill(&mut self) -> Result<bool, String> {
        if self.offset < self.pending.len() {
            return Ok(true);
        }
        loop {
            let message = timeout(IDLE, self.channel.wait())
                .await
                .map_err(|_| "Timed out reading the SCP channel")?;
            match message {
                Some(ChannelMsg::Data { data }) if !data.is_empty() => {
                    self.pending.clear();
                    self.pending.extend_from_slice(&data);
                    self.offset = 0;
                    return Ok(true);
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    exec::capture(&mut self.stderr, &data)
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => self.status = Some(exit_status),
                Some(ChannelMsg::Close | ChannelMsg::ExitSignal { .. }) | None => return Ok(false),
                _ => {}
            }
        }
    }

    async fn byte(&mut self) -> Result<u8, String> {
        if !self.fill().await? {
            return Err(self.ended("The SCP channel closed before the transfer finished"));
        }
        let byte = self.pending[self.offset];
        self.offset += 1;
        Ok(byte)
    }

    async fn line(&mut self) -> Result<Vec<u8>, String> {
        let mut line = Vec::new();
        while line.len() < LINE_LIMIT {
            let byte = self.byte().await?;
            if byte == b'\n' {
                return Ok(line);
            }
            line.push(byte);
        }
        Err("SCP control line is too long".into())
    }

    async fn remote_error(&mut self) -> String {
        self.line().await.map_or_else(
            |error| error,
            |line| format!("SCP server: {}", String::from_utf8_lossy(&line).trim()),
        )
    }

    async fn ack(&mut self) -> Result<(), String> {
        match self.byte().await? {
            0 => Ok(()),
            1 | 2 => Err(self.remote_error().await),
            _ => Err("Invalid SCP acknowledgement".into()),
        }
    }

    async fn write(&self, bytes: &[u8]) -> Result<(), String> {
        timeout(IDLE, self.channel.data(bytes))
            .await
            .map_err(|_| "Timed out writing to the SCP channel")?
            .map_err(message)
    }

    async fn finish(&mut self) -> Result<(), String> {
        timeout(IDLE, self.channel.eof())
            .await
            .map_err(|_| "Timed out closing the SCP input")?
            .map_err(message)?;
        if self.fill().await? {
            return Err("Unexpected trailing data from the SCP server".into());
        }
        if self.status == Some(0) {
            Ok(())
        } else {
            Err(self.ended("The SCP command did not exit successfully"))
        }
    }

    fn ended(&self, context: &str) -> String {
        let details = String::from_utf8_lossy(&self.stderr);
        if details.trim().is_empty() {
            context.into()
        } else {
            format!("{context}: {}", details.trim())
        }
    }
}

fn file_header(line: &[u8], name: &[u8]) -> Result<u64, String> {
    let mut parts = line.splitn(3, |byte| *byte == b' ');
    let mode = parts.next().unwrap_or_default();
    if !(3..=5).contains(&mode.len()) || !mode.iter().all(|byte| (b'0'..=b'7').contains(byte)) {
        return Err("Invalid SCP file permissions".into());
    }
    let length = parts
        .next()
        .and_then(|raw| str::from_utf8(raw).ok())
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse::<u64>().ok())
        .ok_or("Invalid SCP file length")?;
    if parts.next() != Some(name) {
        return Err("SCP returned a file other than the requested file".into());
    }
    Ok(length)
}

pub(in crate::ssh::sftp) async fn download(
    transport: &Transport,
    path: &str,
    gb18030: bool,
    output: &mut (impl AsyncWrite + Unpin),
    maximum: Option<u64>,
    mut progress: impl FnMut(u64, u64),
    cancelled: impl Future<Output = ()>,
) -> Result<Option<u64>, String> {
    let name = super::encoded_basename(path, gb18030)?;
    let command = format!("scp -f -- {}", exec::quote_path(path, gb18030));
    let mut peer = Peer::open(transport, command).await?;
    let result = tokio::select! {
        biased;
        () = cancelled => Ok(None),
        result = async {
            peer.write(&[0]).await?;
            let mut kind = peer.byte().await?;
            if kind == b'T' {
                peer.line().await?;
                peer.write(&[0]).await?;
                kind = peer.byte().await?;
            }
            if matches!(kind, 1 | 2) {
                return Err(peer.remote_error().await);
            }
            if kind != b'C' {
                return Err("SCP requires a single regular file".to_owned());
            }
            let size = file_header(&peer.line().await?, &name)?;
            if maximum.is_some_and(|maximum| maximum < size) {
                return Err("Remote file is too large for the editor".into());
            }
            peer.write(&[0]).await?;
            let mut written = 0;
            progress(written, size);
            while written < size {
                if !peer.fill().await? {
                    return Err(peer.ended("SCP file ended early"));
                }
                let available = peer.pending.len() - peer.offset;
                let count = (size - written).min(available as u64) as usize;
                let end = peer.offset + count;
                output.write_all(&peer.pending[peer.offset..end]).await.map_err(message)?;
                peer.offset = end;
                written += count as u64;
                progress(written, size);
            }
            peer.ack().await?;
            peer.write(&[0]).await?;
            peer.finish().await?;
            output.flush().await.map_err(message)?;
            Ok(Some(written))
        } => result,
    };
    if !matches!(&result, Ok(Some(_))) {
        exec::terminate(&peer.channel).await;
    }
    result
}

pub(in crate::ssh::sftp) async fn upload(
    transport: &Transport,
    path: &str,
    gb18030: bool,
    input: &mut (impl AsyncRead + Unpin),
    size_and_mode: (u64, u32),
    mut progress: impl FnMut(u64, u64),
    cancelled: impl Future<Output = ()>,
) -> Result<Option<u64>, String> {
    let name = super::encoded_basename(path, gb18030)?;
    let parent = super::parent(path);
    let command = format!("scp -t -- {}", exec::quote_path(parent, gb18030));
    let (size, mode) = size_and_mode;
    let mut header = format!("C{:04o} {size} ", mode & 0o7777).into_bytes();
    header.extend_from_slice(&name);
    header.push(b'\n');
    let mut peer = Peer::open(transport, command).await?;
    let result = tokio::select! {
        biased;
        () = cancelled => Ok(None),
        result = async {
            peer.ack().await?;
            peer.write(&header).await?;
            peer.ack().await?;
            let mut buffer = vec![0; 64 * 1024];
            let mut sent = 0;
            progress(sent, size);
            while sent < size {
                let count = (size - sent).min(buffer.len() as u64) as usize;
                let length = input.read(&mut buffer[..count]).await.map_err(message)?;
                if length == 0 {
                    return Err("The source file shrank during SCP upload".to_owned());
                }
                peer.write(&buffer[..length]).await?;
                sent += length as u64;
                progress(sent, size);
            }
            if input.read(&mut buffer[..1]).await.map_err(message)? != 0 {
                return Err("The source file grew during SCP upload".into());
            }
            peer.write(&[0]).await?;
            peer.ack().await?;
            peer.finish().await?;
            Ok(Some(sent))
        } => result,
    };
    if !matches!(&result, Ok(Some(_))) {
        exec::terminate(&peer.channel).await;
    }
    result
}
