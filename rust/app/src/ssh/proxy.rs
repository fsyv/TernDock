use std::io;
use std::net::IpAddr;
use std::pin::Pin;
use std::process::Stdio;
use std::task::{Context, Poll};

use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use tokio::io::{
    AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadBuf,
};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::message;

pub(crate) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub(super) struct Proxy {
    #[serde(rename = "type")]
    kind: String,
    host: String,
    port: u16,
    command: String,
    username: String,
    password: String,
}

impl Proxy {
    pub(super) fn usable(&self) -> bool {
        if self.kind == "command" {
            !self.command.trim().is_empty()
        } else {
            !self.host.trim().is_empty() && self.port != 0
        }
    }

    fn credentials(&self) -> Option<(&str, &str)> {
        (!self.username.is_empty() && !self.password.is_empty())
            .then_some((&self.username, &self.password))
    }

    pub(super) async fn connect(&self, host: &str, port: u16) -> Result<Box<dyn Stream>, String> {
        match self.kind.as_str() {
            "command" => return command(&self.command, host, port).await,
            "http" | "socks5" => {}
            _ => return Err("Unsupported SSH proxy type".into()),
        }
        let mut stream = BufReader::new(direct(&self.host, self.port).await?);
        if self.kind == "http" {
            http(&mut stream, host, port, self.credentials()).await?;
        } else {
            socks5(&mut stream, host, port, self.credentials()).await?;
        }
        Ok(Box::new(stream))
    }
}

pub(crate) async fn direct(host: &str, port: u16) -> Result<TcpStream, String> {
    let stream = TcpStream::connect((unbracket(host), port))
        .await
        .map_err(message)?;
    let _ = stream.set_nodelay(true);
    Ok(stream)
}

pub(super) fn format_address(host: &str, port: u16) -> String {
    if host.contains(':') && !host.starts_with('[') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn unbracket(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
}

pub(crate) async fn http(
    stream: &mut BufReader<impl Stream>,
    host: &str,
    port: u16,
    credentials: Option<(&str, &str)>,
) -> Result<(), String> {
    if host
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || "/?#@".contains(c))
    {
        return Err("Invalid HTTP CONNECT destination".into());
    }
    let address = format_address(host, port);
    let mut request = format!("CONNECT {address} HTTP/1.1\r\nHost: {address}\r\n");
    if let Some((user, password)) = credentials {
        let authorization = STANDARD.encode(format!("{user}:{password}"));
        request.push_str(&format!("Proxy-Authorization: Basic {authorization}\r\n"));
    }
    request.push_str("\r\n");
    stream
        .write_all(request.as_bytes())
        .await
        .map_err(message)?;

    // Consume only the response header, keeping a coalesced SSH greeting available.
    let mut header = Vec::new();
    stream
        .take(32 * 1024)
        .read_until(b'\n', &mut header)
        .await
        .map_err(message)?;
    let line = String::from_utf8_lossy(&header);
    let mut words = line.split_ascii_whitespace();
    let version = words.next();
    let code = words.next();
    if !matches!(version, Some("HTTP/1.0" | "HTTP/1.1")) || code != Some("200") {
        return Err(format!(
            "HTTP proxy error: {}",
            line.trim().chars().take(256).collect::<String>()
        ));
    }
    let mut remaining = 32 * 1024usize - header.len();
    while remaining > 0 {
        header.clear();
        let read = stream
            .take(remaining as u64)
            .read_until(b'\n', &mut header)
            .await
            .map_err(message)?;
        if header == b"\r\n" {
            return Ok(());
        }
        if read == 0 {
            break;
        }
        remaining -= read;
    }
    Err("Incomplete or oversized HTTP proxy response".into())
}

pub(crate) async fn socks4(
    stream: &mut BufReader<impl Stream>,
    host: &str,
    port: u16,
) -> Result<(), String> {
    let address = tokio::net::lookup_host((unbracket(host), port))
        .await
        .map_err(message)?
        .find_map(|address| match address.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
        .ok_or("SOCKS4 destination requires an IPv4 address")?;
    let mut request = [4, 1, 0, 0, 0, 0, 0, 0, 0];
    request[2..4].copy_from_slice(&port.to_be_bytes());
    request[4..8].copy_from_slice(&address.octets());
    stream.write_all(&request).await.map_err(message)?;
    let mut reply = [0; 8];
    stream.read_exact(&mut reply).await.map_err(message)?;
    if reply[..2] != [0, 90] {
        return Err("SOCKS4 connection refused".into());
    }
    Ok(())
}

pub(crate) async fn socks5(
    stream: &mut BufReader<impl Stream>,
    host: &str,
    port: u16,
    credentials: Option<(&str, &str)>,
) -> Result<(), String> {
    let greeting: &[u8] = if credentials.is_some() {
        &[5, 2, 0, 2]
    } else {
        &[5, 1, 0]
    };
    stream.write_all(greeting).await.map_err(message)?;
    let mut method = [0; 2];
    stream.read_exact(&mut method).await.map_err(message)?;
    match (method, credentials) {
        ([5, 0], _) => {}
        ([5, 2], Some((user, password))) => {
            let mut packet = vec![1];
            field(&mut packet, user.as_bytes())?;
            field(&mut packet, password.as_bytes())?;
            stream.write_all(&packet).await.map_err(message)?;
            let mut status = [0; 2];
            stream.read_exact(&mut status).await.map_err(message)?;
            if status != [1, 0] {
                return Err("SOCKS5 authentication failed".into());
            }
        }
        _ => return Err("SOCKS5 authentication method not supported".into()),
    }
    let mut request = vec![5, 1, 0];
    match unbracket(host).parse::<IpAddr>() {
        Ok(IpAddr::V4(address)) => {
            request.push(1);
            request.extend(address.octets());
        }
        Ok(IpAddr::V6(address)) => {
            request.push(4);
            request.extend(address.octets());
        }
        Err(_) => {
            request.push(3);
            field(&mut request, host.as_bytes())?;
        }
    }
    request.extend(port.to_be_bytes());
    stream.write_all(&request).await.map_err(message)?;
    let mut reply = [0; 4];
    stream.read_exact(&mut reply).await.map_err(message)?;
    if reply[0] != 5 || reply[2] != 0 {
        return Err("Invalid SOCKS5 connect reply".into());
    }
    if reply[1] != 0 {
        let descriptions = [
            "",
            "General failure",
            "Connection not allowed",
            "Network unreachable",
            "Host unreachable",
            "Connection refused",
            "TTL expired",
            "Command not supported",
            "Address type not supported",
        ];
        let description = descriptions
            .get(usize::from(reply[1]))
            .unwrap_or(&"Unknown");
        return Err(format!("SOCKS5 error: {description}"));
    }
    let length = match reply[3] {
        1 => 4,
        3 => usize::from(stream.read_u8().await.map_err(message)?),
        4 => 16,
        _ => return Err("Invalid SOCKS5 connect reply".into()),
    };
    stream
        .read_exact(&mut [0; 257][..length + 2])
        .await
        .map_err(message)?;
    Ok(())
}

fn field(packet: &mut Vec<u8>, value: &[u8]) -> Result<(), String> {
    let length = u8::try_from(value.len()).map_err(|_| "SOCKS5 field exceeds 255 bytes")?;
    if length == 0 {
        return Err("SOCKS5 field is empty".into());
    }
    packet.push(length);
    packet.extend(value);
    Ok(())
}

fn substitute(template: &str, host: &str, port: u16) -> Result<String, String> {
    let mut result = String::with_capacity(template.len());
    let mut chars = template.chars().peekable();
    while let Some(character) = chars.next() {
        if character == '%' {
            match chars.peek() {
                Some('%') => {
                    result.push('%');
                    chars.next();
                    continue;
                }
                Some('h') | Some('p') => {
                    let port = port.to_string();
                    let value = if chars.next() == Some('h') {
                        host
                    } else {
                        &port
                    };
                    #[cfg(windows)]
                    {
                        if value.contains(['\0', '\r', '\n', '"', '%', '!']) {
                            return Err(
                                "ProxyCommand target contains unsafe Windows characters".into()
                            );
                        }
                        result.push_str(&format!("\"{value}\""));
                    }
                    #[cfg(not(windows))]
                    result.push_str(&format!("'{}'", value.replace('\'', "'\\''")));
                    continue;
                }
                _ => {}
            }
        }
        result.push(character);
    }
    Ok(result)
}

async fn command(template: &str, host: &str, port: u16) -> Result<Box<dyn Stream>, String> {
    let script = substitute(template, host, port)?;
    let script = script.trim();
    if script.is_empty() {
        return Err("ProxyCommand is required".into());
    }
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt;

        let shell = std::env::var_os("ComSpec").unwrap_or_else(|| "cmd.exe".into());
        let mut shell = std::process::Command::new(shell);
        shell.args(["/d", "/s", "/v:off", "/c"]);
        shell.raw_arg(format!("\"{script}\""));
        shell.creation_flags(0x08000000); // CREATE_NO_WINDOW
        Command::from(shell)
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut shell = Command::new("/bin/sh");
        shell.args(["-c", script]);
        shell
    };
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(message)?;
    let stdin = child.stdin.take().ok_or("Missing ProxyCommand stdin")?;
    let stdout = child.stdout.take().ok_or("Missing ProxyCommand stdout")?;
    let mut stderr = child.stderr.take().ok_or("Missing ProxyCommand stderr")?;
    let diagnostics = tokio::spawn(async move {
        let mut tail = Vec::with_capacity(4096);
        let mut buffer = [0; 4096];
        while let Ok(size @ 1..) = stderr.read(&mut buffer).await {
            let remove = (tail.len() + size).saturating_sub(buffer.len());
            tail.drain(..remove);
            tail.extend_from_slice(&buffer[..size]);
        }
        tail
    });
    let mut stream = BufReader::new(CommandStream {
        stdin,
        stdout,
        child,
        diagnostics,
    });
    if stream.fill_buf().await.map_err(message)?.is_empty() {
        let process = stream.get_mut();
        let status = process.child.wait().await.map_err(message)?;
        let output = (&mut process.diagnostics).await.unwrap_or_default();
        let output = String::from_utf8_lossy(&output);
        return Err(format!("ProxyCommand exited ({status}) {}", output.trim())
            .trim()
            .into());
    }
    Ok(Box::new(stream))
}

struct CommandStream {
    stdin: ChildStdin,
    stdout: ChildStdout,
    child: Child,
    diagnostics: tokio::task::JoinHandle<Vec<u8>>,
}

impl Drop for CommandStream {
    fn drop(&mut self) {
        self.diagnostics.abort();
    }
}

impl AsyncRead for CommandStream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdout).poll_read(context, buffer)
    }
}

impl AsyncWrite for CommandStream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.stdin).poll_write(context, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_flush(context)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.stdin).poll_shutdown(context)
    }
}
