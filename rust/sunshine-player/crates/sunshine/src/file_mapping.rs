// SPDX-License-Identifier: GPL-3.0-or-later

use std::io::{self, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use rustls::{ClientConnection, StreamOwned, pki_types::ServerName};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use tungstenite::client::client_with_config;
use tungstenite::protocol::{Message, WebSocket, WebSocketConfig};
use url::Url;

use crate::{Error, PairedHost, Result};

const CAPABILITY_PATH: &str = "api/v1/file-mapping/capability";
const SESSION_PATH: &str = "/api/v1/file-mapping/session";
const PROTOCOL_VERSION: u32 = 1;
const IO_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_MESSAGE: usize = 2 * 1024 * 1024;
const MAX_READ: u32 = 1024 * 1024;
const DOWNLOAD_CHUNK: u32 = 256 * 1024;

type MappingSocket = WebSocket<StreamOwned<ClientConnection, TcpStream>>;

#[derive(Clone, Debug, Deserialize)]
pub struct SharedFolder {
    pub id: String,
    pub name: String,
    side: String,
    /// The mapping's configured mode, which does not grant write RPC support.
    #[serde(rename = "mode")]
    pub advertised_mode: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RemoteFileEntry {
    pub name: String,
    pub kind: RemoteFileKind,
    pub size: Option<u64>,
}

impl RemoteFileEntry {
    /// A conservative Windows Save As suggestion, never a path to write by itself.
    pub fn suggested_filename(&self) -> Option<&str> {
        let name = self.name.as_str();
        if name.is_empty()
            || name != name.trim()
            || name == "."
            || name == ".."
            || name.ends_with('.')
            || name.chars().any(|ch| {
                ch.is_control()
                    || matches!(ch, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*')
            })
        {
            return None;
        }
        let stem = name
            .split('.')
            .next()
            .unwrap_or_default()
            .to_ascii_uppercase();
        if matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ["COM", "LPT"].into_iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        }) {
            return None;
        }
        Some(name)
    }
}

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum RemoteFileKind {
    Directory,
    File,
    #[serde(other)]
    Other,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DirectoryListing {
    pub entries: Vec<RemoteFileEntry>,
    pub truncated: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct RemoteFileMetadata {
    pub kind: RemoteFileKind,
    pub size: Option<u64>,
}

pub struct FileChunk {
    pub bytes: Vec<u8>,
    pub offset: u64,
    pub total_size: u64,
    pub eof: bool,
}

#[derive(Deserialize)]
struct Capability {
    ok: bool,
    enabled: bool,
    listening: bool,
    version: u32,
    transport: String,
    port: u16,
    #[serde(default)]
    session_endpoint: String,
    #[serde(default)]
    session_url: String,
    #[serde(default)]
    session_token: String,
    #[serde(default)]
    client_uuid: String,
}

impl Capability {
    fn session_url(&self, mut paired: Url) -> Result<Url> {
        if !self.ok {
            return Err(Error::FileMapping("主机未授权文件映射"));
        }
        if !self.enabled || !self.listening {
            return Err(Error::FileMapping(
                "主机没有启用可访问的共享文件夹或文件映射端口未开启",
            ));
        }
        if self.version != PROTOCOL_VERSION || self.transport != "wss" {
            return Err(Error::FileMapping("主机使用了不支持的文件映射版本"));
        }
        if self.client_uuid.is_empty()
            || self.client_uuid.len() > 128
            || self.session_token.is_empty()
            || self.session_token.len() > 512
        {
            return Err(Error::FileMapping("主机没有提供有效的文件映射会话许可"));
        }

        let (port, path) = if self.session_url.is_empty() {
            let path = if self.session_endpoint.is_empty() {
                SESSION_PATH
            } else {
                &self.session_endpoint
            };
            (self.port, path.to_owned())
        } else {
            let advertised = Url::parse(&self.session_url)
                .map_err(|_| Error::FileMapping("主机提供的文件映射地址无效"))?;
            if advertised.scheme() != "wss"
                || advertised.host() != paired.host()
                || !advertised.username().is_empty()
                || advertised.password().is_some()
                || advertised.fragment().is_some()
            {
                return Err(Error::FileMapping("文件映射地址必须属于同一台已配对的主机"));
            }
            (
                advertised.port_or_known_default().unwrap_or(0),
                advertised.path().to_owned(),
            )
        };
        if port == 0 || path != SESSION_PATH {
            return Err(Error::FileMapping("文件映射监听端口或路径无效"));
        }
        paired
            .set_scheme("wss")
            .map_err(|_| Error::FileMapping("文件映射地址不支持 TLS"))?;
        paired
            .set_port(Some(port))
            .map_err(|_| Error::FileMapping("文件映射监听端口无效"))?;
        paired.set_path(&path);
        paired
            .query_pairs_mut()
            .append_pair("token", &self.session_token);
        Ok(paired)
    }
}

#[derive(Deserialize)]
struct HelloReply {
    #[serde(rename = "type")]
    message_type: String,
    version: u32,
    endpoint: String,
    peer_accepted: bool,
    mappings: Vec<SharedFolder>,
}

#[derive(Deserialize)]
struct ReadReply {
    offset: u64,
    bytes_read: usize,
    total_size: u64,
    eof: bool,
    encoding: String,
    data: String,
}

/// One read-only Foundation Sunshine WebSocket session. RPCs are sequential.
/// Run these blocking calls on a worker thread.
pub struct FileMappingSession {
    socket: Option<MappingSocket>,
    folders: Vec<SharedFolder>,
    next_id: u64,
}

impl PairedHost {
    pub fn open_file_mapping(&self) -> Result<FileMappingSession> {
        // The host derives the client UUID from the mTLS certificate. The
        // returned UUID belongs to the one-time token and need not equal our
        // GameStream unique ID.
        let response = self.get(CAPABILITY_PATH, &[], IO_TIMEOUT)?;
        let capability: Capability =
            serde_json::from_str(&response).map_err(|_| Error::Response(CAPABILITY_PATH))?;
        let url = capability.session_url(self.endpoint.path(SESSION_PATH))?;
        let host = match url.host() {
            Some(url::Host::Domain(name)) => name.to_owned(),
            Some(url::Host::Ipv4(address)) => address.to_string(),
            Some(url::Host::Ipv6(address)) => address.to_string(),
            None => return Err(Error::FileMapping("没有文件映射主机地址")),
        };
        let port = url
            .port_or_known_default()
            .ok_or(Error::FileMapping("没有文件映射端口"))?;
        let socket = direct_connect(&host, port)?;
        let server_name = ServerName::try_from(host)
            .map_err(|_| Error::FileMapping("文件映射 TLS 主机名无效"))?;
        let tls = ClientConnection::new(self.transport.paired_tls()?, server_name)
            .map_err(|_| Error::FileMapping("无法建立文件映射 TLS 连接"))?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX_MESSAGE))
            .max_frame_size(Some(MAX_MESSAGE));
        let (mut socket, _) =
            client_with_config(url.as_str(), StreamOwned::new(tls, socket), Some(config))
                .map_err(|_| Error::FileMapping("主机拒绝了 WebSocket 或配对证书校验失败"))?;
        let reply = exchange(
            &mut socket,
            json!({
                "type": "hello",
                "version": PROTOCOL_VERSION,
                "endpoint": "client",
                "client_uuid": capability.client_uuid,
                "mappings": [],
            }),
        )?;
        let hello: HelloReply = serde_json::from_value(reply)
            .map_err(|_| Error::FileMapping("主机返回了无效的文件映射握手"))?;
        if hello.message_type != "hello"
            || hello.endpoint != "host"
            || hello.version != PROTOCOL_VERSION
            || !hello.peer_accepted
        {
            return Err(Error::FileMapping("主机没有确认文件映射会话"));
        }
        let folders = hello
            .mappings
            .into_iter()
            .filter(|mapping| {
                mapping.side == "host" && !mapping.id.is_empty() && mapping.id.len() <= 128
            })
            .collect();
        Ok(FileMappingSession {
            socket: Some(socket),
            folders,
            next_id: 1,
        })
    }
}

impl FileMappingSession {
    pub fn mappings(&self) -> &[SharedFolder] {
        &self.folders
    }

    /// List a mapping-relative directory. The empty path lists the mapping root.
    pub fn list(&mut self, mapping: &str, path: &str) -> Result<DirectoryListing> {
        let mut listing: DirectoryListing = self.rpc("list", mapping, path, None)?;
        let count = listing.entries.len();
        listing
            .entries
            .retain(|item| valid_relative_path(&item.name, false) && !item.name.contains('/'));
        listing.truncated |= count != listing.entries.len();
        Ok(listing)
    }

    pub fn stat(&mut self, mapping: &str, path: &str) -> Result<RemoteFileMetadata> {
        self.rpc("stat", mapping, path, None)
    }

    pub fn read(
        &mut self,
        mapping: &str,
        path: &str,
        offset: u64,
        length: u32,
    ) -> Result<FileChunk> {
        if length == 0 || length > MAX_READ || offset > i64::MAX as u64 {
            return Err(Error::FileMapping("读取范围超出主机接口限制"));
        }
        let reply: ReadReply = self.rpc("read", mapping, path, Some((offset, length)))?;
        if reply.offset != offset
            || reply.bytes_read > length as usize
            || reply.bytes_read.div_ceil(3) * 4 != reply.data.len()
            || reply.encoding != "base64"
        {
            return Err(Error::FileMapping("主机返回了不一致的文件分块"));
        }
        let bytes = STANDARD
            .decode(reply.data)
            .map_err(|_| Error::FileMapping("文件分块编码无效"))?;
        let end = offset
            .checked_add(bytes.len() as u64)
            .ok_or(Error::FileMapping("文件分块超出可寻址范围"))?;
        if bytes.len() != reply.bytes_read
            || end > reply.total_size
            || reply.eof != (end == reply.total_size)
            || (bytes.is_empty() && !reply.eof)
        {
            return Err(Error::FileMapping("主机返回了不完整的文件分块"));
        }
        Ok(FileChunk {
            bytes,
            offset,
            total_size: reply.total_size,
            eof: reply.eof,
        })
    }

    /// Download to a caller-selected writer. On error it may already contain
    /// bytes. Use a temporary file and persist it only after successful return.
    /// The remote name is never interpreted as a local path.
    pub fn download_to(
        &mut self,
        mapping: &str,
        path: &str,
        destination: &mut impl Write,
    ) -> Result<u64> {
        let metadata = self.stat(mapping, path)?;
        if metadata.kind != RemoteFileKind::File {
            return Err(Error::FileMapping("选中的对象不是普通文件"));
        }
        let total = metadata
            .size
            .ok_or(Error::FileMapping("主机未报告文件大小"))?;
        if total > i64::MAX as u64 {
            return Err(Error::FileMapping("文件大小超出主机接口限制"));
        }

        let mut written = 0;
        // Request one block even for an empty file to confirm that the remote
        // server permits reads and still reports the same file size.
        loop {
            let length = (total - written).clamp(1, u64::from(DOWNLOAD_CHUNK)) as u32;
            let chunk = self.read(mapping, path, written, length)?;
            if chunk.total_size != total {
                return Err(Error::FileMapping("文件在传输期间发生了变化"));
            }
            destination.write_all(&chunk.bytes)?;
            written += chunk.bytes.len() as u64;
            if chunk.eof {
                return Ok(written);
            }
        }
    }

    fn rpc<T: DeserializeOwned>(
        &mut self,
        operation: &'static str,
        mapping: &str,
        path: &str,
        range: Option<(u64, u32)>,
    ) -> Result<T> {
        if !valid_relative_path(path, operation != "read") {
            return Err(Error::FileMapping("文件路径必须位于共享文件夹内"));
        }
        if !self.folders.iter().any(|folder| {
            folder.id == mapping
                && folder
                    .capabilities
                    .iter()
                    .any(|capability| capability == operation)
        }) {
            return Err(Error::FileMapping("此共享文件夹不允许所请求的操作"));
        }
        let socket = self
            .socket
            .as_mut()
            .ok_or(Error::FileMapping("文件映射会话已关闭"))?;
        let id = self.next_id;
        self.next_id = id
            .checked_add(1)
            .ok_or(Error::FileMapping("文件映射会话请求编号用尽"))?;
        let mut request = json!({ "type": operation, "id": id, "mapping": mapping, "path": path });
        if let Some((offset, len)) = range {
            request["offset"] = json!(offset);
            request["length"] = json!(len);
        }

        let reply = match exchange(socket, request) {
            Ok(reply) => reply,
            Err(error) => {
                self.socket = None;
                return Err(error);
            }
        };
        if reply["id"].as_u64() != Some(id) {
            self.socket = None;
            return Err(Error::FileMapping("主机响应没有匹配当前文件请求"));
        }
        if reply["type"] == "error" {
            return Err(Error::FileMapping(remote_error(reply["code"].as_str())));
        }
        if reply["type"] != "result"
            || reply["ok"] != true
            || reply["mapping"] != mapping
            || reply["path"] != path
        {
            self.socket = None;
            return Err(Error::FileMapping("主机返回了意外的文件映射响应"));
        }
        serde_json::from_value(reply).map_err(|_| Error::FileMapping("主机返回了无效的文件数据"))
    }
}

fn valid_relative_path(path: &str, root_ok: bool) -> bool {
    if path.is_empty() {
        return root_ok;
    }
    path.len() <= 4096
        && !path
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, ':' | '\\'))
        && path
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn remote_error(code: Option<&str>) -> &'static str {
    match code {
        Some("not_directory") => "远端路径不是文件夹",
        Some("not_file") => "远端路径不是普通文件",
        Some("file_too_large") => "文件超出了主机配置的大小上限",
        Some("open_failed") => "主机无法读取该文件",
        Some("missing_mapping" | "mapping_not_found") => "共享文件夹已移除",
        Some("permission_denied" | "forbidden") => "主机未授权访问该文件夹",
        _ => "主机拒绝了文件请求",
    }
}

fn direct_connect(host: &str, port: u16) -> Result<TcpStream> {
    let started = Instant::now();
    let addresses = (host, port).to_socket_addrs()?;
    let mut last_error = None;
    for address in addresses {
        let timeout = IO_TIMEOUT.saturating_sub(started.elapsed());
        if timeout.is_zero() {
            return Err(Error::Timeout("文件映射连接"));
        }
        match TcpStream::connect_timeout(&address, timeout) {
            Ok(socket) => {
                socket.set_read_timeout(Some(IO_TIMEOUT))?;
                socket.set_write_timeout(Some(IO_TIMEOUT))?;
                return Ok(socket);
            }
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error
        .map(Error::FileIo)
        .unwrap_or(Error::FileMapping("文件映射地址无法解析")))
}

fn exchange(socket: &mut MappingSocket, request: Value) -> Result<Value> {
    socket
        .send(Message::Text(request.to_string().into()))
        .map_err(websocket_error)?;
    let started = Instant::now();
    loop {
        let remaining = IO_TIMEOUT.saturating_sub(started.elapsed());
        if remaining.is_zero() {
            return Err(Error::Timeout("文件映射响应"));
        }
        socket.get_mut().sock.set_read_timeout(Some(remaining))?;
        match socket.read().map_err(websocket_error)? {
            Message::Text(text) => {
                return serde_json::from_str(text.as_str())
                    .map_err(|_| Error::FileMapping("文件映射响应不是 JSON"));
            }
            Message::Ping(_) | Message::Pong(_) => {}
            _ => return Err(Error::FileMapping("文件映射会话收到非预期的数据或已关闭")),
        }
    }
}

fn websocket_error(error: tungstenite::Error) -> Error {
    if let tungstenite::Error::Io(error) = error {
        return match error.kind() {
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => Error::Timeout("文件映射通信"),
            _ => Error::FileIo(error),
        };
    }
    Error::FileMapping("文件映射 WebSocket 通信失败")
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader, Read};
    use std::net::TcpListener;
    use std::sync::Arc;

    use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
    use rustls::{RootCertStore, ServerConfig, ServerConnection, server::WebPkiClientVerifier};
    use tungstenite::handshake::server::{Request, Response};

    use super::*;
    use crate::{
        Identity,
        transport::{Endpoint, Transport},
    };

    const CLIENT_UUID: &str = "paired-deskferry";
    const CONTENT: &[u8] = b"PNG\0example file\n";
    const TOKEN: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    fn accept_tls(
        listener: &TcpListener,
        config: Arc<ServerConfig>,
    ) -> StreamOwned<ServerConnection, TcpStream> {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(IO_TIMEOUT)).unwrap();
        socket.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        StreamOwned::new(ServerConnection::new(config).unwrap(), socket)
    }

    #[test]
    fn downloads_from_paired_host_using_certificate_and_websocket_token() {
        let host = Identity::generate().unwrap();
        let client = Identity::generate().unwrap();
        let server_cert = CertificateDer::from(host.certificate_der().to_vec());
        let client_cert = CertificateDer::from(client.certificate_der().to_vec());
        let mut roots = RootCertStore::empty();
        roots.add(client_cert.clone()).unwrap();
        let verifier = WebPkiClientVerifier::builder_with_provider(
            Arc::new(roots),
            Arc::new(rustls::crypto::ring::default_provider()),
        )
        .build()
        .unwrap();
        let tls = Arc::new(
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(verifier)
                .with_single_cert(
                    vec![server_cert.clone()],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(host.private_key_der().to_vec())),
                )
                .unwrap(),
        );
        let api = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let websocket = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let api_port = api.local_addr().unwrap().port();
        let mapping_port = websocket.local_addr().unwrap().port();

        let server = std::thread::spawn(move || {
            let mut stream = accept_tls(&api, tls.clone());
            let mut reader = BufReader::new(&mut stream);
            let headers: Vec<_> = reader
                .by_ref()
                .lines()
                .map(|line| line.unwrap())
                .take_while(|line| !line.is_empty())
                .collect();
            assert!(headers[0].starts_with("GET /api/v1/file-mapping/capability?"));
            assert_eq!(stream.conn.peer_certificates().unwrap()[0], client_cert);
            let payload = json!({
                "ok": true, "enabled": true, "listening": true,
                "version": 1, "transport": "wss", "control": "json", "data": "binary",
                "session_endpoint": SESSION_PATH, "session_url": "",
                "session_token": TOKEN, "port": mapping_port, "client_uuid": CLIENT_UUID,
                "features": ["mappings", "transfer_jobs", "explicit_authorization", "cancel_job"]
            })
            .to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}", payload.len()).unwrap();
            stream.flush().unwrap();

            let stream = accept_tls(&websocket, tls);
            let verify_token = |request: &Request, response: Response| {
                assert_eq!(request.uri().path(), SESSION_PATH);
                assert_eq!(request.uri().query().unwrap(), format!("token={TOKEN}"));
                Ok(response)
            };
            let mut ws = tungstenite::accept_hdr(stream, verify_token).unwrap();
            let hello: Value =
                serde_json::from_str(ws.read().unwrap().into_text().unwrap().as_str()).unwrap();
            assert_eq!(
                hello,
                json!({
                    "type": "hello", "version": 1, "endpoint": "client", "client_uuid": CLIENT_UUID, "mappings": []
                })
            );
            ws.send(Message::Text(
                json!({
                    "type": "hello", "version": 1, "endpoint": "host", "peer_accepted": true,
                    "mappings": [{
                        "id": "test", "name": "测试共享", "side": "host", "mode": "readwrite",
                        "capabilities": ["list","stat","read"]
                    }]
                })
                .to_string()
                .into(),
            ))
            .unwrap();

            for (id, operation, path) in [
                (1, "list", ""),
                (2, "stat", "截图.png"),
                (3, "read", "截图.png"),
            ] {
                let request: Value =
                    serde_json::from_str(ws.read().unwrap().into_text().unwrap().as_str()).unwrap();
                assert_eq!(request["type"], operation);
                assert_eq!(request["mapping"], "test");
                assert_eq!(request["id"], id);
                assert_eq!(request["path"], path);
                let mut answer = json!({"type": "result", "id": id, "ok": true, "mapping": "test", "path": path});
                match operation {
                    "list" => {
                        answer["entries"] =
                            json!([{"name":"截图.png","kind":"file","size":CONTENT.len()}]);
                        answer["truncated"] = json!(false);
                    }
                    "stat" => {
                        answer["kind"] = json!("file");
                        answer["size"] = json!(CONTENT.len());
                    }
                    "read" => {
                        assert_eq!(request["offset"], 0);
                        assert_eq!(request["length"], CONTENT.len());
                        answer["offset"] = json!(0);
                        answer["bytes_read"] = json!(CONTENT.len());
                        answer["total_size"] = json!(CONTENT.len());
                        answer["eof"] = json!(true);
                        answer["encoding"] = json!("base64");
                        answer["data"] = json!(STANDARD.encode(CONTENT));
                    }
                    _ => unreachable!(),
                }
                ws.send(Message::Text(answer.to_string().into())).unwrap();
            }
        });

        let paired = PairedHost {
            endpoint: Endpoint::new("127.0.0.1", api_port, true).unwrap(),
            id: client.unique_id().to_owned(),
            transport: Transport::pinned(&client, server_cert.as_ref()).unwrap(),
        };
        let mut file_mapping = paired.open_file_mapping().unwrap();
        assert_eq!(file_mapping.mappings()[0].name, "测试共享");
        assert!(
            !file_mapping.mappings()[0]
                .capabilities
                .iter()
                .any(|op| op == "write")
        );
        let list = file_mapping.list("test", "").unwrap();
        assert_eq!(list.entries[0].suggested_filename(), Some("截图.png"));
        assert!(file_mapping.list("test", "../private").is_err());
        let mut bytes = Vec::new();
        assert_eq!(
            file_mapping
                .download_to("test", "截图.png", &mut bytes)
                .unwrap(),
            CONTENT.len() as u64
        );
        assert_eq!(bytes, CONTENT);
        server.join().unwrap();
    }

    #[test]
    fn rejects_redirected_socket_paths_and_unsafe_destination_suggestions() {
        let paired = Url::parse("https://sunshine.local:47984").unwrap();
        let mut capability: Capability = serde_json::from_value(json!({
            "ok": true, "enabled": true, "listening": true, "version": 1, "transport": "wss",
            "port": 48006, "session_endpoint": SESSION_PATH, "session_token": TOKEN, "client_uuid": CLIENT_UUID
        })).unwrap();
        let target = capability.session_url(paired.clone()).unwrap();
        assert_eq!(target.port(), Some(48006));
        assert_eq!(target.query().unwrap(), format!("token={TOKEN}"));
        capability.session_url = format!("wss://other.local:48006{SESSION_PATH}");
        assert!(capability.session_url(paired.clone()).is_err());
        capability.session_url = "wss://sunshine.local:48006/other".into();
        assert!(capability.session_url(paired).is_err());

        for invalid in [
            "",
            ".",
            "..",
            "../a",
            "a\\b",
            "C:/a",
            "a/../../b",
            "/tmp/a",
            "a//b",
        ] {
            assert!(!valid_relative_path(invalid, false));
        }
        for invalid in [
            "..",
            "a/b",
            "a:stream",
            "COM1.txt",
            "LPT¹.txt",
            "CONOUT$",
            "trailing.",
        ] {
            let entry = RemoteFileEntry {
                name: invalid.into(),
                kind: RemoteFileKind::File,
                size: None,
            };
            assert_eq!(entry.suggested_filename(), None, "{invalid}");
        }
    }
}
