use std::{
    io::Cursor,
    sync::{Arc, Mutex},
};

use rustls::{
    ClientConfig, DigitallySignedStruct, Error, ProtocolVersion, RootCertStore, SignatureScheme,
    client::{
        WebPkiServerVerifier,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    },
    pki_types::{CertificateDer, ServerName, UnixTime, pem::PemObject},
};
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::{TlsConnector, client::TlsStream};
use x509_parser::parse_x509_certificate;

#[derive(Debug)]
struct ReviewVerifier {
    standard: Arc<WebPkiServerVerifier>,
    reason: Arc<Mutex<Option<String>>>,
}

impl ServerCertVerifier for ReviewVerifier {
    fn verify_server_cert(
        &self,
        cert: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        match self
            .standard
            .verify_server_cert(cert, chain, name, ocsp, now)
        {
            Err(error @ Error::InvalidCertificate(_)) => {
                *self.reason.lock().unwrap() = Some(error.to_string());
                // All application I/O stays suspended pending the host's certificate decision.
                Ok(ServerCertVerified::assertion())
            }
            result => result,
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.standard
            .verify_tls12_signature(message, certificate, signature)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        self.standard
            .verify_tls13_signature(message, certificate, signature)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.standard.supported_verify_schemes()
    }
}

pub(super) struct Handshake<T> {
    pub(super) socket: TlsStream<T>,
    pub(super) result: Value,
    pub(super) review: Option<Value>,
}

pub(super) async fn connect<T: AsyncRead + AsyncWrite + Unpin>(
    socket: T,
    endpoint: &super::Endpoint,
    options: &Value,
) -> Result<Handshake<T>, String> {
    let servername = options["servername"].as_str();
    let name = ServerName::try_from(servername.unwrap_or(&endpoint.host).to_owned())
        .map_err(|_| "Byte stream TLS server name is invalid")?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let roots = if let Some(pem) = options["caPem"].as_str() {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_reader_iter(Cursor::new(pem)) {
            roots
                .add(cert.map_err(|_| "Byte stream TLS CA bundle is invalid")?)
                .map_err(|_| "Byte stream TLS CA bundle is invalid")?;
        }
        if roots.is_empty() {
            return Err("Byte stream TLS CA bundle is empty".into());
        }
        roots
    } else {
        RootCertStore {
            roots: webpki_roots::TLS_SERVER_ROOTS.to_vec(),
        }
    };
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|_| "Byte stream TLS configuration is invalid")?;
    let reason = Arc::new(Mutex::new(None));
    let config = if options["allowSelfSigned"] == true {
        let standard = WebPkiServerVerifier::builder_with_provider(Arc::new(roots), provider)
            .build()
            .map_err(|_| "Byte stream TLS CA bundle is invalid")?;
        config
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(ReviewVerifier {
                standard,
                reason: reason.clone(),
            }))
            .with_no_client_auth()
    } else {
        config.with_root_certificates(roots).with_no_client_auth()
    };
    let socket = tokio::time::timeout(
        super::CONNECT_TIMEOUT,
        TlsConnector::from(Arc::new(config)).connect(name, socket),
    )
    .await
    .map_err(|_| "Byte stream TLS handshake timed out")?
    .map_err(|_| "Byte stream TLS validation failed")?;
    let connection = socket.get_ref().1;
    let der = connection
        .peer_certificates()
        .and_then(|certs| certs.first())
        .ok_or("TLS server did not present a verifiable certificate")?;
    let fingerprint = ring::digest::digest(&ring::digest::SHA256, der.as_ref())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":");
    let (_, certificate) = parse_x509_certificate(der.as_ref())
        .map_err(|_| "TLS server did not present a verifiable certificate")?;
    let subject = bounded(certificate.subject().to_string(), 512);
    let reason = reason.lock().unwrap().take();
    let protocol = match connection.protocol_version() {
        Some(ProtocolVersion::TLSv1_2) => "TLSv1.2",
        Some(ProtocolVersion::TLSv1_3) => "TLSv1.3",
        _ => return Err("Unsupported byte stream TLS protocol".into()),
    };
    let result = json!({"upgraded":true, "authorized":reason.is_none(), "protocol":protocol,
        "fingerprint256":fingerprint, "subject":subject});
    let review = reason.map(|reason| {
        let mut value = json!({"kind":"network.stream.tlsConfirm", "endpoint":endpoint.name,
            "fingerprint256":fingerprint, "subject":subject,
            "issuer":bounded(certificate.issuer().to_string(), 512),
            "validTo":bounded(certificate.validity().not_after.to_string(), 128), "reason":bounded(reason, 256)});
        if let Some(name) = servername.or_else(|| endpoint.host.parse::<std::net::IpAddr>().is_err().then_some(endpoint.host.as_str())) {
            value["servername"] = json!(name);
        }
        value
    });
    Ok(Handshake {
        socket,
        result,
        review,
    })
}

fn bounded(value: String, max_chars: usize) -> String {
    value
        .chars()
        .filter(|char| !char.is_control())
        .take(max_chars)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ServerConfig, pki_types::PrivateKeyDer};
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::{TcpListener, TcpStream},
    };
    use tokio_rustls::TlsAcceptor;

    #[tokio::test]
    #[ignore = "requires OpenSSL to create a disposable certificate"]
    async fn validates_private_ca_and_reports_the_fingerprint_for_review() {
        let directory = tempfile::tempdir().unwrap();
        let cert = directory.path().join("echo.crt");
        let key = directory.path().join("echo.key");
        let config = directory.path().join("openssl.cnf");
        std::fs::write(&config, "[req]\ndistinguished_name=dn\n[dn]\n").unwrap();
        let created = std::process::Command::new("openssl")
            .args([
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=Netcatty byte stream test",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-config",
            ])
            .arg(&config)
            .arg("-keyout")
            .arg(&key)
            .arg("-out")
            .arg(&cert)
            .output()
            .unwrap();
        assert!(
            created.status.success(),
            "{}",
            String::from_utf8_lossy(&created.stderr)
        );
        let roots = std::fs::read_to_string(&cert).unwrap();
        let der = CertificateDer::from_pem_file(cert).unwrap();
        let key = PrivateKeyDer::from_pem_file(key).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let config = ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![der], key)
            .unwrap();
        let acceptor = TlsAcceptor::from(Arc::new(config));
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
            .await
            .unwrap();
        let address = listener.local_addr().unwrap();
        let endpoint = super::super::Endpoint::parse(&format!("tcp://{address}")).unwrap();
        let server = tokio::spawn(async move {
            for index in 0..3 {
                let (mut tcp, _) = listener.accept().await.unwrap();
                if index == 1 {
                    assert_eq!(tcp.read_u8().await.unwrap(), 42);
                    tcp.write_u8(24).await.unwrap();
                }
                let session = acceptor.accept(tcp).await;
                if index == 0 {
                    assert!(session.is_err());
                } else if index == 1 {
                    let mut session = session.unwrap();
                    let mut bytes = [0; 4];
                    session.read_exact(&mut bytes).await.unwrap();
                    session.write_all(&bytes).await.unwrap();
                    session.flush().await.unwrap();
                } else {
                    assert!(session.is_ok());
                }
            }
        });

        let tcp = TcpStream::connect(address).await.unwrap();
        assert!(connect(tcp, &endpoint, &json!({})).await.is_err());
        let mut tcp = TcpStream::connect(address).await.unwrap();
        tcp.write_u8(42).await.unwrap();
        assert_eq!(tcp.read_u8().await.unwrap(), 24);
        let trusted = connect(tcp, &endpoint, &json!({"caPem":roots}))
            .await
            .unwrap();
        assert!(trusted.review.is_none());
        assert_eq!(trusted.result["authorized"], true);
        let mut socket = trusted.socket;
        socket.write_all(&[0, 200, 254, 13]).await.unwrap();
        socket.flush().await.unwrap();
        let mut received = [0; 4];
        socket.read_exact(&mut received).await.unwrap();
        assert_eq!(received, [0, 200, 254, 13]);

        let tcp = TcpStream::connect(address).await.unwrap();
        let untrusted = connect(tcp, &endpoint, &json!({"allowSelfSigned":true}))
            .await
            .unwrap();
        assert_eq!(untrusted.result["authorized"], false);
        let review = untrusted.review.unwrap();
        assert_eq!(review["endpoint"], endpoint.name);
        assert_eq!(review["fingerprint256"], trusted.result["fingerprint256"]);
        assert_eq!(
            review["fingerprint256"]
                .as_str()
                .unwrap()
                .split(':')
                .count(),
            32
        );
        server.await.unwrap();
    }
}
