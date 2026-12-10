use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::fs::File;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;

use crate::stream_terminal::StreamIo;

const SOH: u8 = 1;
const STX: u8 = 2;
const EOT: u8 = 4;
const ACK: u8 = 6;
const NAK: u8 = 21;
const CAN: u8 = 24;
const CRC_REQUEST: u8 = b'C';
const RETRIES: usize = 10;
const WAIT: Duration = Duration::from_secs(60);
const ABORT: &[u8] = &[CAN, CAN, CAN, CAN, CAN, 8, 8, 8, 8, 8];

pub enum Request {
    Send(PathBuf),
    Receive(PathBuf),
}

#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
}

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn value(self) -> Value {
        json!({ "success": false, "error": self.message, "code": self.code })
    }
}

impl From<std::io::Error> for Failure {
    fn from(error: std::io::Error) -> Self {
        let code = if matches!(
            error.kind(),
            std::io::ErrorKind::UnexpectedEof | std::io::ErrorKind::BrokenPipe
        ) {
            "YMODEM_SERIAL_CLOSED"
        } else {
            "YMODEM_TRANSFER_ERROR"
        };
        Self::new(code, error.to_string())
    }
}

type TransferResult<T> = Result<T, Failure>;

pub async fn transfer(
    connection: &mut dyn StreamIo,
    request: Request,
    mut cancelled: tokio::sync::watch::Receiver<bool>,
) -> Value {
    let receiving = matches!(request, Request::Receive(_));
    let result = tokio::select! {
        biased;
        _ = cancelled.wait_for(|cancelled| *cancelled) => {
            Err(Failure::new("YMODEM_CANCELLED", "YMODEM transfer cancelled"))
        }
        result = async {
            let mut peer = Peer { stream: connection, unread: None };
            match request {
                Request::Send(path) => peer.send_file(&path).await,
                Request::Receive(path) => peer.receive(&path).await,
            }
        } => result,
    };
    match result {
        Ok(value) => value,
        Err(error) => {
            if error.code == "YMODEM_CANCELLED"
                || (receiving && error.code != "YMODEM_REMOTE_CANCELLED")
            {
                let _ = timeout(Duration::from_secs(2), connection.write_all(ABORT)).await;
            }
            error.value()
        }
    }
}

struct Peer<'a> {
    stream: &'a mut dyn StreamIo,
    unread: Option<u8>,
}

enum Frame {
    End,
    Block {
        sequence: u8,
        payload: Vec<u8>,
        valid: bool,
    },
}

impl Peer<'_> {
    async fn byte(&mut self, wait: Duration) -> TransferResult<u8> {
        if let Some(byte) = self.unread.take() {
            return Ok(byte);
        }
        timeout(wait, self.stream.read_u8())
            .await
            .map_err(|_| Failure::new("YMODEM_TIMEOUT", "Timed out waiting for YMODEM peer"))?
            .map_err(Failure::from)
    }

    async fn next_control(&mut self) -> TransferResult<u8> {
        loop {
            let next = self.byte(WAIT).await?;
            if next != CAN {
                return Ok(next);
            }
            match self.byte(Duration::from_secs(1)).await {
                Ok(CAN) => {
                    return Err(Failure::new(
                        "YMODEM_REMOTE_CANCELLED",
                        "YMODEM transfer cancelled by peer",
                    ));
                }
                Ok(other) => self.unread = Some(other),
                Err(error) if error.code == "YMODEM_TIMEOUT" => {}
                Err(error) => return Err(error),
            }
        }
    }

    async fn expect(&mut self, allowed: &[u8]) -> TransferResult<u8> {
        loop {
            let received = self.next_control().await?;
            if allowed.contains(&received) {
                return Ok(received);
            }
            if !matches!(received, ACK | NAK | CRC_REQUEST) {
                return Err(Failure::new(
                    "YMODEM_TRANSFER_ERROR",
                    format!("Unexpected YMODEM response: 0x{received:02x}"),
                ));
            }
        }
    }

    async fn write(&mut self, bytes: &[u8]) -> TransferResult<()> {
        timeout(WAIT, self.stream.write_all(bytes))
            .await
            .map_err(|_| Failure::new("YMODEM_TIMEOUT", "Timed out writing to YMODEM peer"))??;
        Ok(())
    }

    async fn packet(&mut self, packet: &[u8]) -> TransferResult<usize> {
        for attempt in 1..=RETRIES {
            self.write(packet).await?;
            if self.expect(&[ACK, NAK]).await? == ACK {
                return Ok(attempt);
            }
        }
        Err(Failure::new(
            "YMODEM_RETRY_LIMIT",
            "YMODEM receiver rejected the packet too many times",
        ))
    }

    async fn send_file(&mut self, path: &Path) -> TransferResult<Value> {
        let mut file = File::open(path).await?;
        let metadata = file.metadata().await?;
        if !metadata.is_file() {
            return Err(Failure::new(
                "YMODEM_NOT_FILE",
                "Selected path is not a file",
            ));
        }
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let total = metadata.len();
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_secs());
        let info = format!("{name}\0{total} {mtime:o} 100644");
        let mut header = vec![0; if info.len() < 128 { 128 } else { 1024 }];
        if info.len() >= header.len() {
            return Err(Failure::new(
                "YMODEM_TRANSFER_ERROR",
                "File name is too long for a YMODEM header",
            ));
        }
        header[..info.len()].copy_from_slice(info.as_bytes());
        let packet = create_packet(0, &header);
        self.expect(&[CRC_REQUEST]).await?;
        let mut sent = self.packet(&packet).await?;
        let mut ready = false;
        for _ in 0..RETRIES {
            if self.expect(&[CRC_REQUEST, NAK]).await? == CRC_REQUEST {
                ready = true;
                break;
            }
            sent += self.packet(&packet).await?;
        }
        if !ready {
            return Err(Failure::new(
                "YMODEM_RETRY_LIMIT",
                "YMODEM receiver did not request data after header",
            ));
        }

        let mut remaining = total;
        let mut sequence = 1u8;
        while remaining > 0 {
            let mut payload = [0x1a; 1024];
            let length = remaining.min(1024) as usize;
            file.read_exact(&mut payload[..length]).await?;
            sent += self.packet(&create_packet(sequence, &payload)).await?;
            remaining -= length as u64;
            sequence = sequence.wrapping_add(1);
        }
        self.write(&[EOT]).await?;
        if self.expect(&[NAK, ACK]).await? == NAK {
            self.write(&[EOT]).await?;
            self.expect(&[ACK]).await?;
        }
        self.expect(&[CRC_REQUEST]).await?;
        self.packet(&create_packet(0, &[0; 128])).await?;
        Ok(json!({
            "success": true, "fileName": name, "totalBytes": total, "writtenBytes": total, "packetsSent": sent
        }))
    }

    async fn frame(&mut self) -> TransferResult<Frame> {
        let header = self.next_control().await?;
        let size = match header {
            EOT => return Ok(Frame::End),
            SOH => 128,
            STX => 1024,
            _ => {
                return Err(Failure::new(
                    "YMODEM_TRANSFER_ERROR",
                    format!("Unexpected YMODEM packet header: 0x{header:02x}"),
                ));
            }
        };
        let mut block = vec![0; size + 4];
        timeout(WAIT, self.stream.read_exact(&mut block))
            .await
            .map_err(|_| Failure::new("YMODEM_TIMEOUT", "Timed out reading a YMODEM block"))??;
        let sequence = block[0];
        let received_crc = u16::from_be_bytes([block[size + 2], block[size + 3]]);
        let payload = block[2..size + 2].to_vec();
        Ok(Frame::Block {
            sequence,
            valid: block[1] == !sequence && crc16(&payload) == received_crc,
            payload,
        })
    }

    async fn header(&mut self) -> TransferResult<Vec<u8>> {
        for _ in 0..RETRIES {
            self.write(&[CRC_REQUEST]).await?;
            match self.frame().await {
                Ok(Frame::Block {
                    sequence: 0,
                    valid: true,
                    payload,
                }) => return Ok(payload),
                Ok(Frame::End)
                | Ok(Frame::Block {
                    sequence: 255,
                    valid: true,
                    ..
                }) => self.write(&[ACK]).await?,
                Ok(_) => self.write(&[NAK]).await?,
                Err(error) if error.code == "YMODEM_TIMEOUT" => {}
                Err(error) => return Err(error),
            }
        }
        Err(Failure::new(
            "YMODEM_RETRY_LIMIT",
            "YMODEM sender did not provide a valid file header",
        ))
    }

    async fn receive_file(&mut self, writer: &mut File, total: u64) -> TransferResult<u64> {
        let mut expected = 1u8;
        let mut written = 0;
        let mut failures = 0;
        loop {
            match self.frame().await {
                Ok(Frame::End) => {
                    self.write(&[NAK]).await?;
                    if !matches!(self.frame().await?, Frame::End) {
                        return Err(Failure::new(
                            "YMODEM_EOT_EXPECTED",
                            "YMODEM sender did not confirm end of file",
                        ));
                    }
                    if written != total {
                        return Err(Failure::new(
                            "YMODEM_INCOMPLETE_FILE",
                            format!("YMODEM received incomplete file ({written}/{total} bytes)"),
                        ));
                    }
                    return Ok(written);
                }
                Ok(Frame::Block {
                    sequence,
                    valid: true,
                    payload,
                }) if sequence == expected => {
                    let length = (total - written).min(payload.len() as u64) as usize;
                    writer.write_all(&payload[..length]).await?;
                    written += length as u64;
                    expected = expected.wrapping_add(1);
                    failures = 0;
                    self.write(&[ACK]).await?;
                }
                Ok(Frame::Block {
                    sequence,
                    valid: true,
                    ..
                }) if sequence == expected.wrapping_sub(1) => {
                    self.write(&[ACK]).await?;
                }
                Err(error) if error.code != "YMODEM_TIMEOUT" => return Err(error),
                _ => {
                    failures += 1;
                    if failures >= RETRIES {
                        return Err(Failure::new(
                            "YMODEM_RETRY_LIMIT",
                            "YMODEM sender sent too many invalid packets",
                        ));
                    }
                    self.write(&[NAK]).await?;
                }
            }
        }
    }

    async fn receive(&mut self, directory: &Path) -> TransferResult<Value> {
        let directory = tokio::fs::canonicalize(directory).await.map_err(|_| {
            Failure::new(
                "YMODEM_DESTINATION_NOT_DIRECTORY",
                "Selected destination is not a directory",
            )
        })?;
        if !tokio::fs::metadata(&directory).await?.is_dir() {
            return Err(Failure::new(
                "YMODEM_DESTINATION_NOT_DIRECTORY",
                "Selected destination is not a directory",
            ));
        }
        let mut files = Vec::new();
        let mut total = 0u64;
        loop {
            let header = self.header().await?;
            let Some((name, size)) = file_info(&header)? else {
                self.write(&[ACK]).await?;
                break;
            };
            let temp = tempfile::NamedTempFile::new_in(&directory)?;
            let mut writer = File::from_std(temp.reopen()?);
            self.write(&[ACK, CRC_REQUEST]).await?;
            let received = self.receive_file(&mut writer, size).await?;
            writer.sync_all().await?;
            drop(writer);
            let destination = store_file(temp, &directory, &name)?;
            self.write(&[ACK]).await?;
            total = total.saturating_add(received);
            files.push(json!({
                "fileName": destination.file_name().unwrap_or_default().to_string_lossy(),
                "filePath": destination,
                "totalBytes": size,
                "writtenBytes": received,
            }));
        }
        let mut result = json!({
            "success": true, "fileCount": files.len(), "totalBytes": total, "writtenBytes": total, "files": files,
        });
        if let Some(first) = result["files"].get(0) {
            let first_name = first["fileName"].clone();
            let first_path = first["filePath"].clone();
            result["fileName"] = first_name;
            result["filePath"] = first_path;
        }
        Ok(result)
    }
}

fn crc16(bytes: &[u8]) -> u16 {
    bytes.iter().fold(0, |crc, byte| {
        let code = (crc >> 8) ^ u16::from(*byte);
        let code = code ^ (code >> 4);
        (crc << 8) ^ (code << 12) ^ (code << 5) ^ code
    })
}

fn create_packet(sequence: u8, payload: &[u8]) -> Vec<u8> {
    let mut packet = Vec::with_capacity(payload.len() + 5);
    packet.extend([
        if payload.len() == 128 { SOH } else { STX },
        sequence,
        !sequence,
    ]);
    packet.extend_from_slice(payload);
    packet.extend(crc16(payload).to_be_bytes());
    packet
}

fn file_info(header: &[u8]) -> TransferResult<Option<(String, u64)>> {
    let mut fields = header.split(|byte| *byte == 0);
    let filename = String::from_utf8_lossy(fields.next().unwrap_or_default());
    if filename.is_empty() {
        return Ok(None);
    }
    let raw = filename.rsplit(['\\', '/']).next().unwrap_or_default();
    let sanitized = raw
        .chars()
        .map(|character| {
            if character.is_ascii_control() || "<>:\"/\\|?*".contains(character) {
                '_'
            } else {
                character
            }
        })
        .collect::<String>();
    let name = sanitized.trim().trim_end_matches(['.', ' ']);
    let name = if name.is_empty() {
        "ymodem-received.bin"
    } else {
        name
    };
    let metadata = String::from_utf8_lossy(fields.next().unwrap_or_default());
    let size = metadata
        .split_ascii_whitespace()
        .next()
        .filter(|text| text.bytes().all(|byte| byte.is_ascii_digit()))
        .and_then(|text| text.parse().ok())
        .ok_or_else(|| {
            Failure::new(
                "YMODEM_INVALID_SIZE",
                "YMODEM file header has an invalid size",
            )
        })?;
    let base = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let reserved = cfg!(windows)
        && (matches!(base.as_str(), "CON" | "PRN" | "AUX" | "NUL")
            || base
                .strip_prefix("COM")
                .or_else(|| base.strip_prefix("LPT"))
                .is_some_and(|digit| {
                    matches!(
                        digit,
                        "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                    )
                }));
    Ok(Some((
        if reserved {
            format!("_{name}")
        } else {
            name.into()
        },
        size,
    )))
}

fn store_file(
    mut temp: tempfile::NamedTempFile,
    directory: &Path,
    name: &str,
) -> TransferResult<PathBuf> {
    let name = Path::new(name);
    let stem = name.file_stem().unwrap_or_default().to_string_lossy();
    let extension = name
        .extension()
        .map(|value| format!(".{}", value.to_string_lossy()))
        .unwrap_or_default();
    for attempt in 0..10_000 {
        let target = if attempt == 0 {
            directory.join(name)
        } else {
            directory.join(format!("{stem} ({attempt}){extension}"))
        };
        match temp.persist_noclobber(&target) {
            Ok(_) => return Ok(target),
            Err(error) if error.error.kind() == std::io::ErrorKind::AlreadyExists => {
                temp = error.file
            }
            Err(error) => return Err(error.error.into()),
        }
    }
    Err(Failure::new(
        "YMODEM_DESTINATION_EXISTS",
        "Could not choose a destination file name",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn transfers_file_without_overwriting_existing_name() {
        let source = tempfile::tempdir().unwrap();
        let target = tempfile::tempdir().unwrap();
        let data = (0..3033).map(|n| (n % 251) as u8).collect::<Vec<_>>();
        let name = "串口.bin";
        let path = source.path().join(name);
        tokio::fs::write(&path, &data).await.unwrap();
        tokio::fs::write(target.path().join(name), b"existing")
            .await
            .unwrap();
        let (mut left, mut right) = tokio::io::duplex(2048);
        let sent = async {
            Peer {
                stream: &mut left,
                unread: None,
            }
            .send_file(&path)
            .await
        };
        let received = async {
            Peer {
                stream: &mut right,
                unread: None,
            }
            .receive(target.path())
            .await
        };
        let (sent, received) = timeout(Duration::from_secs(5), async {
            tokio::join!(sent, received)
        })
        .await
        .unwrap();
        assert_eq!(sent.unwrap()["writtenBytes"], data.len());
        assert_eq!(received.unwrap()["fileName"], "串口 (1).bin");
        assert_eq!(
            tokio::fs::read(target.path().join("串口 (1).bin"))
                .await
                .unwrap(),
            data
        );
        assert_eq!(
            tokio::fs::read(target.path().join(name)).await.unwrap(),
            b"existing"
        );
    }

    #[test]
    fn packet_crc_and_untrusted_destination_names() {
        assert_eq!(crc16(b"123456789"), 0x31c3);
        let actual = file_info(b"..\\..\\outside:report.txt\0 1 ")
            .unwrap()
            .unwrap();
        assert_eq!(actual, ("outside_report.txt".into(), 1));
    }
}
