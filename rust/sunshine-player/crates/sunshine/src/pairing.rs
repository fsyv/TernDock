// SPDX-License-Identifier: GPL-3.0-or-later

use std::time::Duration;

use aes::Aes128;
use aes::cipher::{Array, BlockCipherDecrypt, BlockCipherEncrypt, KeyInit};
use rand::{CryptoRng, Rng, RngCore, rngs::OsRng};
use rcgen::{CertificateParams, DistinguishedName, DnType, KeyPair, PKCS_RSA_SHA256};
use rsa::pkcs8::{DecodePrivateKey, DecodePublicKey, EncodePrivateKey, LineEnding};
use rsa::{Pkcs1v15Sign, RsaPrivateKey, RsaPublicKey};
use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use x509_parser::pem::parse_x509_pem;
use zeroize::Zeroizing;

use crate::transport::{Endpoint, Transport};
use crate::{Error, Host, REQUEST_TIMEOUT, Result, field, xml_document};

// Foundation keeps a PIN request pending for five minutes. Allow its
// explicit 408 response to arrive before the local transport times out.
const USER_PIN_TIMEOUT: Duration = Duration::from_secs(305);
const SECRET_BYTES: usize = 16;

/// Persistent GameStream client credentials. Store the private key using the
/// platform's secure storage and keep the same certificate between connections.
pub struct Identity {
    pem: Vec<u8>,
    certificate_der: Vec<u8>,
    private_key: RsaPrivateKey,
    private_key_der: Zeroizing<Vec<u8>>,
    unique_id: String,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let private_key = RsaPrivateKey::new(&mut OsRng, 2048)
            .map_err(|_| Error::Certificate("无法生成客户端 RSA 密钥"))?;
        let pkcs8 = private_key
            .to_pkcs8_der()
            .map_err(|_| Error::Certificate("无法编码客户端私钥"))?;
        let key_der = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_bytes()));
        let key_pair = KeyPair::from_der_and_sign_algo(&key_der, &PKCS_RSA_SHA256)
            .map_err(|_| Error::Certificate("无法创建客户端签名密钥"))?;
        let mut params = CertificateParams::default();
        let mut name = DistinguishedName::new();
        name.push(DnType::CommonName, "TernDock GameStream Client");
        params.distinguished_name = name;
        let certificate = params
            .self_signed(&key_pair)
            .map_err(|_| Error::Certificate("无法签发客户端配对证书"))?;
        let pem = certificate.pem().into_bytes();
        Ok(Self::from_parts(
            pem,
            certificate.der().to_vec(),
            private_key,
            pkcs8.as_bytes().to_vec(),
        ))
    }

    pub fn from_pem(certificate: &[u8], private_key: &[u8]) -> Result<Self> {
        let (_, cert_pem) = parse_x509_pem(certificate)
            .map_err(|_| Error::Certificate("客户端证书 PEM 格式无效"))?;
        let private_key = std::str::from_utf8(private_key)
            .ok()
            .and_then(|bytes| RsaPrivateKey::from_pkcs8_pem(bytes).ok())
            .ok_or(Error::Certificate("客户端私钥 PEM 格式无效"))?;
        let pkcs8 = private_key
            .to_pkcs8_der()
            .map_err(|_| Error::Certificate("无法编码客户端私钥"))?;
        let certificate_der = cert_pem.contents;
        let (_, cert) = x509_parser::parse_x509_certificate(&certificate_der)
            .map_err(|_| Error::Certificate("客户端证书无法解析"))?;
        let public_key = RsaPublicKey::from_public_key_der(cert.public_key().raw)
            .map_err(|_| Error::Certificate("客户端公钥无效"))?;
        if public_key != private_key.to_public_key() {
            return Err(Error::Certificate("客户端证书和私钥不匹配"));
        }
        Ok(Self::from_parts(
            certificate.to_vec(),
            certificate_der,
            private_key,
            pkcs8.as_bytes().to_vec(),
        ))
    }

    fn from_parts(
        pem: Vec<u8>,
        certificate_der: Vec<u8>,
        private_key: RsaPrivateKey,
        private_key_der: Vec<u8>,
    ) -> Self {
        // The unique ID is a 16-character hexadecimal identity. Deriving
        // it from the certificate makes restoring the same pair deterministic.
        let fingerprint = Sha256::digest(&certificate_der);
        let unique_id = hex::encode(&fingerprint[..8]);
        Self {
            pem,
            certificate_der,
            private_key,
            private_key_der: Zeroizing::new(private_key_der),
            unique_id,
        }
    }

    pub fn certificate_pem(&self) -> &[u8] {
        &self.pem
    }

    pub fn private_key_pem(&self) -> Result<String> {
        self.private_key
            .to_pkcs8_pem(LineEnding::LF)
            .map(|pem| pem.to_string())
            .map_err(|_| Error::Certificate("无法编码客户端私钥"))
    }

    pub fn unique_id(&self) -> &str {
        &self.unique_id
    }

    pub(crate) fn certificate_der(&self) -> &[u8] {
        &self.certificate_der
    }

    pub(crate) fn private_key_der(&self) -> &[u8] {
        &self.private_key_der
    }
}

pub fn generate_pin() -> String {
    format!("{:04}", OsRng.gen_range(0..10_000))
}

impl Host {
    /// Wait for the PIN to be entered on the Sunshine host, then verify its
    /// key possession and PIN response before returning a usable TLS pin.
    /// Call on a worker thread while displaying the PIN.
    pub fn pair(&self, identity: &Identity, pin: &str) -> Result<Vec<u8>> {
        self.pair_while(identity, pin, || true)
    }

    /// A cancelled tab can still receive the pending HTTP response. Never
    /// continue its challenge exchange or register a new client afterwards.
    pub fn pair_while(
        &self,
        identity: &Identity,
        pin: &str,
        active: impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        self.pair_named_while(identity, pin, crate::transport::CLIENT_NAME, active)
    }

    /// Label only the pending request. Never derive this name from the PIN.
    pub fn pair_named_while(
        &self,
        identity: &Identity,
        pin: &str,
        request_name: &str,
        active: impl Fn() -> bool,
    ) -> Result<Vec<u8>> {
        if pin.len() != 4 || !pin.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(Error::InvalidPin);
        }
        let endpoint = Endpoint::new(&self.address, self.http_port, false)?;
        let transport = Transport::http()?;
        let stage = |name: &str, value: &str, timeout| {
            transport.get(
                &endpoint,
                "pair",
                identity.unique_id(),
                &[
                    ("devicename", crate::transport::CLIENT_NAME),
                    ("updateState", "1"),
                    (name, value),
                ],
                timeout,
            )
        };

        let mut random = OsRng;
        let salt = random_secret(&mut random)?;
        let gen7 = self
            .info
            .app_version
            .split('.')
            .next()
            .and_then(|part| part.parse::<u32>().ok())
            .is_some_and(|major| major >= 7);
        let derived = digest(gen7, &[&salt, pin.as_bytes()]);
        let mut aes_key = [0; 16];
        aes_key.copy_from_slice(&derived[..16]);

        check_active(&active)?;
        let server_cert = transport.get(
            &endpoint,
            "pair",
            identity.unique_id(),
            &[
                ("devicename", request_name),
                ("updateState", "1"),
                ("phrase", "getservercert"),
                ("salt", &hex::encode(salt)),
                ("clientcert", &hex::encode(identity.certificate_pem())),
            ],
            USER_PIN_TIMEOUT,
        )?;
        check_active(&active)?;
        let received = pair_bytes(&server_cert, "plaincert", "等待主机确认 PIN")?;
        let verified = (|| {
            let (_, pem) = parse_x509_pem(&received)
                .map_err(|_| Error::Certificate("无法读取主机证书 PEM"))?;
            let certificate_der = pem.contents;
            let (_, x509) = x509_parser::parse_x509_certificate(&certificate_der)
                .map_err(|_| Error::Certificate("无法解析主机配对证书"))?;
            let server_key = RsaPublicKey::from_public_key_der(x509.public_key().raw)
                .map_err(|_| Error::Certificate("无法读取主机公钥"))?;
            let (_, client_x509) = x509_parser::parse_x509_certificate(identity.certificate_der())
                .map_err(|_| Error::Certificate("无法解析本机配对证书"))?;

            let client_challenge = random_secret(&mut random)?;
            let challenge = pair_cipher(&client_challenge, &aes_key, true)?;
            let response = stage("clientchallenge", &hex::encode(challenge), REQUEST_TIMEOUT)?;
            let challenge_response = pair_bytes(&response, "challengeresponse", "校验主机挑战")?;
            let decrypted = pair_cipher(&challenge_response, &aes_key, false)?;
            let hash_size = derived.len();
            let server_challenge = decrypted
                .get(hash_size..hash_size + SECRET_BYTES)
                .ok_or(Error::Pair("主机挑战长度无效"))?;
            let challenge_hash = &decrypted[..hash_size];

            let client_secret = random_secret(&mut random)?;
            let mut client_response = digest(
                gen7,
                &[
                    server_challenge,
                    client_x509.signature_value.data.as_ref(),
                    &client_secret,
                ],
            );
            client_response.resize(32, 0);
            let response = stage(
                "serverchallengeresp",
                &hex::encode(pair_cipher(&client_response, &aes_key, true)?),
                REQUEST_TIMEOUT,
            )?;
            let pairing_secret = pair_bytes(&response, "pairingsecret", "验证主机密钥")?;
            if pairing_secret.len() <= SECRET_BYTES {
                return Err(Error::Pair("主机密钥响应长度无效"));
            }
            let (server_secret, signature) = pairing_secret.split_at(SECRET_BYTES);
            server_key
                .verify(
                    Pkcs1v15Sign::new::<Sha256>(),
                    &Sha256::digest(server_secret),
                    signature,
                )
                .map_err(|_| Error::Certificate("主机未能证明配对证书私钥所有权"))?;

            let expected = digest(
                gen7,
                &[
                    &client_challenge,
                    x509.signature_value.data.as_ref(),
                    server_secret,
                ],
            );
            if !bool::from(expected.ct_eq(challenge_hash)) {
                return Err(Error::WrongPin);
            }
            let signature = identity
                .private_key
                .sign_with_rng(
                    &mut random,
                    Pkcs1v15Sign::new::<Sha256>(),
                    &Sha256::digest(client_secret),
                )
                .map_err(|_| Error::Certificate("客户端配对签名失败"))?;
            let mut secret = client_secret.to_vec();
            secret.extend(signature);
            check_active(&active)?;
            // Foundation commits the certificate before sending this receipt.
            // A lost reply is ambiguous. Never resubmit the signature. Only
            // the pinned TLS challenge AND matching paired serverinfo below
            // can establish success. Explicit denials remain terminal.
            check_signature_receipt(stage(
                "clientpairingsecret",
                &hex::encode(secret),
                REQUEST_TIMEOUT,
            ))?;
            check_active(&active)?;

            let paired = self.paired(identity, &certificate_der)?;
            // These final two requests are read-only on Foundation. Never
            // replay the PIN request, challenges, client signature or launch.
            confirm_with_retry(&active, || {
                let response = paired.get(
                    "pair",
                    &[
                        ("devicename", crate::transport::CLIENT_NAME),
                        ("updateState", "1"),
                        ("phrase", "pairchallenge"),
                    ],
                    REQUEST_TIMEOUT,
                )?;
                check_pair(&response, "校验加密连接")?;
                Ok(())
            })?;
            let info = confirm_with_retry(&active, || paired.info())?;
            if !info.paired {
                return Err(Error::Pair("验证主机配对状态"));
            }
            if info.id != self.info.id {
                return Err(Error::Certificate("配对后的主机标识与发现结果不同"));
            }
            Ok(certificate_der)
        })();
        if verified.is_err() {
            let _ = transport.get(
                &endpoint,
                "unpair",
                identity.unique_id(),
                &[],
                REQUEST_TIMEOUT,
            );
        }
        verified
    }
}

fn check_signature_receipt(receipt: Result<String>) -> Result<()> {
    match receipt {
        Ok(body) => check_pair(&body, "提交本机签名").map(|_| ()),
        Err(Error::Network { .. } | Error::Timeout(_)) => Ok(()),
        Err(err) => Err(err),
    }
}

fn check_active(active: &impl Fn() -> bool) -> Result<()> {
    if active() {
        Ok(())
    } else {
        Err(Error::Pair("配对已取消"))
    }
}

fn confirm_with_retry<T>(
    active: &impl Fn() -> bool,
    mut request: impl FnMut() -> Result<T>,
) -> Result<T> {
    let mut delays = [250, 750].into_iter();
    loop {
        check_active(active)?;
        match request() {
            Err(
                err @ (Error::Network { .. }
                | Error::Timeout(_)
                | Error::Host {
                    status: 502..=504, ..
                }),
            ) => {
                let Some(delay) = delays.next() else {
                    return Err(err);
                };
                std::thread::sleep(Duration::from_millis(delay));
            }
            other => return other,
        }
    }
}

fn random_secret(rng: &mut (impl RngCore + CryptoRng)) -> Result<[u8; SECRET_BYTES]> {
    let mut secret = [0; SECRET_BYTES];
    rng.try_fill_bytes(&mut secret).map_err(|_| Error::Random)?;
    Ok(secret)
}

fn digest(gen7: bool, parts: &[&[u8]]) -> Vec<u8> {
    fn hash<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
        let mut hasher = D::new();
        for part in parts {
            hasher.update(part);
        }
        hasher.finalize().to_vec()
    }
    if gen7 {
        hash::<Sha256>(parts)
    } else {
        hash::<Sha1>(parts)
    }
}

fn pair_cipher(data: &[u8], key: &[u8; 16], encrypt: bool) -> Result<Vec<u8>> {
    if !data.len().is_multiple_of(16) || data.is_empty() {
        return Err(Error::Pair("主机挑战密文长度无效"));
    }
    let cipher = Aes128::new(&Array::from(*key));
    let mut blocks = data.to_vec();
    for bytes in blocks.as_chunks_mut::<16>().0 {
        let mut block = Array::from(*bytes);
        if encrypt {
            cipher.encrypt_block(&mut block);
        } else {
            cipher.decrypt_block(&mut block);
        }
        bytes.copy_from_slice(&block);
    }
    Ok(blocks)
}

fn check_pair<'a>(body: &'a str, label: &'static str) -> Result<roxmltree::Document<'a>> {
    let doc = xml_document(body, label)?;
    if field(doc.root_element(), "paired") != "1" {
        return Err(Error::Pair(label));
    }
    Ok(doc)
}

fn pair_bytes(body: &str, name: &str, label: &'static str) -> Result<Vec<u8>> {
    let doc = check_pair(body, label)?;
    let value = field(doc.root_element(), name);
    if value.is_empty() {
        return Err(Error::Pair(label));
    }
    hex::decode(value).map_err(|_| Error::Pair(label))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_signature_reply_allows_confirmation_but_denial_stops_pairing() {
        assert!(check_signature_receipt(Err(Error::Timeout("提交本机签名"))).is_ok());
        assert!(
            check_signature_receipt(Ok(
                r#"<root status_code="200"><paired>0</paired></root>"#.into()
            ))
            .is_err()
        );
        assert!(check_signature_receipt(Ok("not xml".into())).is_err());
        assert!(
            check_signature_receipt(Err(Error::Host {
                stage: "提交本机签名",
                status: 403,
                message: String::new(),
            }))
            .is_err()
        );
    }

    #[test]
    fn confirmation_retries_a_transient_failure_but_not_a_rejection() {
        let mut calls = 0;
        let result = confirm_with_retry(&|| true, || {
            calls += 1;
            if calls == 1 {
                Err(Error::Timeout("serverinfo"))
            } else {
                Ok(())
            }
        });
        assert!(result.is_ok());
        assert_eq!(calls, 2);
        let result: Result<()> = confirm_with_retry(&|| true, || {
            calls += 1;
            Err(Error::Pair("rejected"))
        });
        assert!(matches!(result, Err(Error::Pair("rejected"))));
        assert_eq!(calls, 3);
        let cancelled: Result<()> = confirm_with_retry(&|| false, || panic!("cancelled"));
        assert!(cancelled.is_err());
    }

    #[test]
    fn game_stream_cipher_matches_unpadded_aes_reference_vector() {
        let key = hex::decode("000102030405060708090a0b0c0d0e0f")
            .unwrap()
            .try_into()
            .unwrap();
        let plaintext = hex::decode("00112233445566778899aabbccddeeff").unwrap();
        let expected = hex::decode("69c4e0d86a7b0430d8cdb78070b4c55a").unwrap();
        assert_eq!(pair_cipher(&plaintext, &key, true).unwrap(), expected);
        assert_eq!(pair_cipher(&expected, &key, false).unwrap(), plaintext);
        assert!(pair_cipher(&expected[..15], &key, false).is_err());
    }
}
