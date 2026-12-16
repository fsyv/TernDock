// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt;
use std::io::Read;
use std::net::Ipv6Addr;
use std::sync::Arc;
use std::time::Duration;

use rand::{RngCore, rngs::OsRng};
use reqwest::blocking::{Client, RequestBuilder};
use reqwest::header::{CONNECTION, CONTENT_TYPE};
use reqwest::redirect::Policy;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{WebPkiSupportedAlgorithms, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::{
    CertificateError, ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme,
};
use sha2::{Digest, Sha256};
use url::Url;

use crate::{Error, Identity, Result};

const BODY_LIMIT: u64 = 2 * 1024 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(4);
pub(crate) const CLIENT_NAME: &str = "TernDock";

pub(crate) struct Endpoint(Url);

impl Endpoint {
    pub(crate) fn new(host: &str, port: u16, tls: bool) -> Result<Self> {
        let scheme = if tls { "https" } else { "http" };
        let authority = if host.parse::<Ipv6Addr>().is_ok() {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        Url::parse(&format!("{scheme}://{authority}:{port}/"))
            .map(Endpoint)
            .map_err(|_| Error::Address)
    }

    fn request_url(
        &self,
        endpoint: &str,
        id: &str,
        request_id: &str,
        args: &[(&str, &str)],
    ) -> Url {
        let mut url = self.0.clone();
        url.set_path(endpoint);
        // Foundation prefers clientname over devicename in its pending list.
        let client_name = if endpoint == "pair" {
            args.iter()
                .find_map(|&(key, value)| (key == "devicename").then_some(value))
                .unwrap_or(CLIENT_NAME)
        } else {
            CLIENT_NAME
        };
        url.query_pairs_mut()
            .append_pair("uniqueid", id)
            .append_pair("uuid", request_id)
            .append_pair("clientname", client_name)
            .extend_pairs(args.iter().copied());
        url
    }

    pub(crate) fn path(&self, path: &str) -> Url {
        let mut url = self.0.clone();
        url.set_path(path);
        url
    }
}

struct PairedTls {
    config: Arc<ClientConfig>,
    server_pin: [u8; 32],
}

pub(crate) struct Transport(Client, Option<PairedTls>);

impl Transport {
    fn builder() -> reqwest::blocking::ClientBuilder {
        Client::builder()
            .user_agent(CLIENT_NAME)
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .pool_max_idle_per_host(2)
    }

    pub(crate) fn http() -> Result<Self> {
        // Reqwest initializes a TLS backend even when all the request URLs are HTTP.
        let tls =
            ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .map_err(|_| Error::Certificate("无法初始化 TLS"))?
                .with_root_certificates(RootCertStore::empty())
                .with_no_client_auth();
        // The plain HTTP transport is only used for discovery and pairing.
        // Foundation can close its socket immediately after sending a reply,
        // without a Connection header. Never reuse that socket for the next
        // challenge, even if the FIN has not arrived yet.
        Self::builder()
            .pool_max_idle_per_host(0)
            .tls_backend_preconfigured(tls)
            .build()
            .map(|client| Self(client, None))
            .map_err(|error| network("HTTP", error))
    }

    pub(crate) fn pinned(identity: &Identity, certificate: &[u8]) -> Result<Self> {
        let (_, _) = x509_parser::parse_x509_certificate(certificate)
            .map_err(|_| Error::Certificate("受控主机证书格式有误"))?;
        let provider = rustls::crypto::ring::default_provider();
        let verification = PinnedCertificate {
            certificate: CertificateDer::from(certificate.to_vec()),
            algorithms: provider.signature_verification_algorithms,
        };
        let tls = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .map_err(|_| Error::Certificate("无法初始化 TLS"))?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(verification))
            .with_client_auth_cert(
                vec![CertificateDer::from(identity.certificate_der().to_vec())],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    identity.private_key_der().to_vec(),
                )),
            )
            .map_err(|_| Error::Certificate("无法载入客户端证书和密钥"))?;

        let config = Arc::new(tls);
        Self::builder()
            .https_only(true)
            .tls_backend_preconfigured(config.as_ref().clone())
            .build()
            .map(|client| {
                Self(
                    client,
                    Some(PairedTls {
                        config,
                        server_pin: Sha256::digest(certificate).into(),
                    }),
                )
            })
            .map_err(|error| network("HTTPS", error))
    }

    pub(crate) fn paired_tls(&self) -> Result<Arc<ClientConfig>> {
        self.1
            .as_ref()
            .map(|tls| tls.config.clone())
            .ok_or(Error::FileMapping("需要完成主机配对"))
    }

    pub(crate) fn distinct_server_pin(&self, other: &Self) -> bool {
        matches!((&self.1, &other.1), (Some(a), Some(b)) if a.server_pin != b.server_pin)
    }

    pub(crate) fn get(
        &self,
        endpoint: &Endpoint,
        stage: &'static str,
        id: &str,
        args: &[(&str, &str)],
        timeout: Duration,
    ) -> Result<String> {
        let mut nonce = [0; 16];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| Error::Random)?;
        let url = endpoint.request_url(stage, id, &hex::encode(nonce), args);
        let mut request = self.0.get(url).timeout(timeout);
        let stage = if stage == "pair" {
            // This includes the final HTTPS challenge. Keep credentials and
            // query values out of errors, but identify the failing round trip.
            request = request.header(CONNECTION, "close");
            pairing_stage(args)
        } else {
            stage
        };
        let bytes = request_bytes(request, stage, BODY_LIMIT)?;
        let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&bytes);
        std::str::from_utf8(bytes)
            .map(str::to_owned)
            .map_err(|_| Error::Response(stage))
    }

    pub(crate) fn post_clipboard_blob(
        &self,
        endpoint: &Endpoint,
        path: &str,
        mime: &'static str,
        bytes: Vec<u8>,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let request = self
            .0
            .post(endpoint.path(path))
            .timeout(timeout)
            .header(CONTENT_TYPE, "application/octet-stream")
            .header("X-Clipboard-Mime", mime)
            .body(bytes);
        request_bytes(request, "上传剪贴板", 16 * 1024)
    }

    pub(crate) fn post_json(
        &self,
        endpoint: &Endpoint,
        path: &'static str,
        id: &str,
        body: Vec<u8>,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        let mut nonce = [0; 16];
        OsRng
            .try_fill_bytes(&mut nonce)
            .map_err(|_| Error::Random)?;
        let url = endpoint.request_url(path, id, &hex::encode(nonce), &[]);
        let request = self
            .0
            .post(url)
            .timeout(timeout)
            .header(CONTENT_TYPE, "application/json")
            .body(body);
        request_bytes(request, path, 16 * 1024)
    }

    pub(crate) fn get_clipboard_blob(
        &self,
        endpoint: &Endpoint,
        path: &str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        self.get_bytes(endpoint, path, "下载剪贴板", limit, timeout)
    }

    pub(crate) fn poster(&self, endpoint: &Endpoint, id: &str, app: u32) -> Result<Vec<u8>> {
        let url = endpoint.request_url(
            "appasset",
            id,
            &hex::encode(rand::random::<[u8; 16]>()),
            &[("appid", &app.to_string()), ("type", "poster")],
        );
        request_bytes(
            self.0.get(url).timeout(Duration::from_secs(6)),
            "appasset",
            2 * 1024 * 1024,
        )
    }

    pub(crate) fn get_bytes(
        &self,
        endpoint: &Endpoint,
        path: &str,
        stage: &'static str,
        limit: usize,
        timeout: Duration,
    ) -> Result<Vec<u8>> {
        request_bytes(
            self.0.get(endpoint.path(path)).timeout(timeout),
            stage,
            limit as u64,
        )
    }
}

fn pairing_stage(args: &[(&str, &str)]) -> &'static str {
    for &(key, value) in args {
        match (key, value) {
            ("phrase", "getservercert") => return "等待主机确认 PIN",
            ("clientchallenge", _) => return "校验主机挑战",
            ("serverchallengeresp", _) => return "验证主机密钥",
            ("clientpairingsecret", _) => return "提交本机签名",
            ("phrase", "pairchallenge") => return "校验加密连接",
            _ => {}
        }
    }
    "pair"
}

fn request_bytes(request: RequestBuilder, stage: &'static str, limit: u64) -> Result<Vec<u8>> {
    let response = request.send().map_err(|error| network(stage, error))?;
    if !response.status().is_success() {
        return Err(Error::Host {
            stage,
            status: response.status().as_u16().into(),
            message: response
                .status()
                .canonical_reason()
                .unwrap_or_default()
                .to_owned(),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit)
    {
        return Err(Error::Response(stage));
    }
    let mut bytes = Vec::new();
    response
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| {
            if error.kind() == std::io::ErrorKind::TimedOut {
                Error::Timeout(stage)
            } else {
                Error::Response(stage)
            }
        })?;
    if bytes.len() as u64 > limit {
        return Err(Error::Response(stage));
    }
    Ok(bytes)
}

fn network(stage: &'static str, error: reqwest::Error) -> Error {
    if error.is_timeout() {
        return Error::Timeout(stage);
    }
    // Pairing and RTSP setup query strings contain secrets.
    Error::Network {
        stage,
        source: error.without_url(),
    }
}

struct PinnedCertificate {
    certificate: CertificateDer<'static>,
    algorithms: WebPkiSupportedAlgorithms,
}

impl fmt::Debug for PinnedCertificate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("PinnedCertificate")
    }
}

impl ServerCertVerifier for PinnedCertificate {
    fn verify_server_cert(
        &self,
        certificate: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        if certificate == &self.certificate {
            Ok(ServerCertVerified::assertion())
        } else {
            Err(rustls::Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ))
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(message, certificate, signature, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, certificate, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use std::io::{self, BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    use rustls::{ServerConfig, ServerConnection, StreamOwned};

    use super::*;

    const CONNECT: Duration = Duration::from_secs(3);

    fn accept(listener: &TcpListener) -> TcpStream {
        let (socket, _) = listener.accept().unwrap();
        socket.set_read_timeout(Some(CONNECT)).unwrap();
        socket.set_write_timeout(Some(CONNECT)).unwrap();
        socket
    }

    fn read_headers(reader: &mut impl BufRead) -> io::Result<String> {
        let mut request = String::new();
        for line in reader.lines() {
            let line = line?;
            if line.is_empty() {
                break;
            }
            request.push_str(&line);
            request.push('\n');
        }
        Ok(request)
    }

    #[test]
    fn pairing_does_not_reuse_a_connection_waiting_for_the_hosts_fin() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let endpoint =
            Endpoint::new("127.0.0.1", listener.local_addr().unwrap().port(), false).unwrap();
        let server = thread::spawn(move || {
            for field in [
                "clientchallenge",
                "serverchallengeresp",
                "clientpairingsecret",
            ] {
                let mut socket = accept(&listener);
                let request = read_headers(&mut BufReader::new(&mut socket)).unwrap();
                assert!(request.starts_with("GET /pair?"));
                assert!(request.contains(field));
                assert!(
                    request
                        .lines()
                        .any(|line| line.eq_ignore_ascii_case("connection: close"))
                );
                // Do not advertise closure in the reply. Delay the FIN until
                // the peer closes, so the test doesn't depend on scheduling.
                write!(socket, "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok").unwrap();
                assert_eq!(socket.read(&mut [0; 1]).unwrap(), 0);
            }
        });
        let transport = Transport::http().unwrap();
        for field in [
            "clientchallenge",
            "serverchallengeresp",
            "clientpairingsecret",
        ] {
            let reply = transport.get(&endpoint, "pair", "test", &[(field, "test")], CONNECT);
            assert_eq!(reply.unwrap(), "ok");
        }
        server.join().unwrap();
    }

    #[test]
    fn http_probe_does_not_follow_redirects() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            let mut socket = accept(&listener);
            let request = read_headers(&mut BufReader::new(&mut socket)).unwrap();
            assert!(request.starts_with("GET /serverinfo?"));
            write!(socket, "HTTP/1.1 302 Found\r\nLocation: /redirected\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").unwrap();
        });
        let result = Transport::http().unwrap().get(
            &Endpoint::new("127.0.0.1", port, false).unwrap(),
            "serverinfo",
            "test",
            &[],
            CONNECT,
        );
        assert!(matches!(result, Err(Error::Host { status: 302, .. })));
        server.join().unwrap();
    }

    #[test]
    fn pinned_tls_handles_normal_requests_and_binary_clipboard_roundtrip() {
        const BLOB_ID: &str = "87dc7167-a9d3-4e45-9341-127adabcde00";
        const CLIPBOARD: &[u8] = b"\x89PNG\r\n\x1a\n\0PNG";
        let matching = Identity::generate().unwrap();
        let different = Identity::generate().unwrap();
        let serialized = matching.private_key_pem().unwrap();
        let reloaded =
            Identity::from_pem(matching.certificate_pem(), serialized.as_bytes()).unwrap();
        assert_eq!(matching.unique_id(), reloaded.unique_id());

        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let endpoint = Endpoint::new("127.0.0.1", port, true).unwrap();
        let config =
            ServerConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(matching.certificate_der().to_vec())],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                        matching.private_key_der().to_vec(),
                    )),
                )
                .unwrap();
        let server = thread::spawn(move || {
            let config = Arc::new(config);
            let mut rejected = StreamOwned::new(
                ServerConnection::new(config.clone()).unwrap(),
                accept(&listener),
            );
            assert!(read_headers(&mut BufReader::new(&mut rejected)).is_err());
            let next = || {
                StreamOwned::new(
                    ServerConnection::new(config.clone()).unwrap(),
                    accept(&listener),
                )
            };
            let mut accepted = next();
            assert!(
                read_headers(&mut BufReader::new(&mut accepted))
                    .unwrap()
                    .starts_with("GET /serverinfo?")
            );
            write!(
                accepted,
                "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
            )
            .unwrap();
            accepted.flush().unwrap();

            let mut upload = next();
            let mut request = BufReader::new(&mut upload);
            let headers = read_headers(&mut request).unwrap().to_ascii_lowercase();
            assert!(headers.starts_with("post /api/v1/clipboard/blob http/1.1\n"));
            assert!(headers.contains("content-type: application/octet-stream\n"));
            assert!(headers.contains("x-clipboard-mime: image/png\n"));
            assert!(headers.contains(&format!("content-length: {}\n", CLIPBOARD.len())));
            let mut uploaded = [0; CLIPBOARD.len()];
            request.read_exact(&mut uploaded).unwrap();
            assert_eq!(&uploaded, CLIPBOARD);
            let receipt = format!(r#"{{"id":"{BLOB_ID}","size":{}}}"#, CLIPBOARD.len());
            write!(
                upload,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{receipt}",
                receipt.len()
            )
            .unwrap();
            upload.flush().unwrap();

            let mut download = next();
            let headers = read_headers(&mut BufReader::new(&mut download)).unwrap();
            assert!(
                headers.starts_with(&format!("GET /api/v1/clipboard/blob/{BLOB_ID} HTTP/1.1\n"))
            );
            write!(download, "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", CLIPBOARD.len()).unwrap();
            download.write_all(CLIPBOARD).unwrap();
            download.flush().unwrap();
        });
        let failed = Transport::pinned(&reloaded, different.certificate_der())
            .unwrap()
            .get(&endpoint, "serverinfo", reloaded.unique_id(), &[], CONNECT);
        assert!(matches!(failed, Err(Error::Network { .. })));
        let transport = Transport::pinned(&reloaded, matching.certificate_der()).unwrap();
        let result = transport
            .get(&endpoint, "serverinfo", reloaded.unique_id(), &[], CONNECT)
            .unwrap();
        assert_eq!(result, "ok");
        let paired = crate::PairedHost {
            endpoint,
            id: reloaded.unique_id().to_owned(),
            transport,
        };
        let reference = paired
            .upload_clipboard_blob(crate::ClipboardMime::Png, CLIPBOARD.to_vec())
            .unwrap();
        let wire = reference.to_wire().unwrap();
        let reference = crate::ClipboardReference::from_wire(&wire).unwrap();
        assert_eq!(
            paired.download_clipboard_blob(&reference).unwrap(),
            CLIPBOARD
        );
        server.join().unwrap();
    }
}
