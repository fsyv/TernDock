use std::borrow::Cow;

use russh::keys::Algorithm;
use russh::{Preferred, cipher, compression, kex, mac};
use serde::{Deserialize, Serialize};

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
pub(super) struct Settings {
    pub(super) legacy_algorithms: Option<bool>,
    skip_ecdsa_host_key: bool,
    algorithm_overrides: Option<Overrides>,
}

#[derive(Clone, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default, rename_all = "camelCase")]
struct Overrides {
    kex: Vec<String>,
    cipher: Vec<String>,
    hmac: Vec<String>,
    server_host_key: Vec<String>,
    compress: Vec<String>,
}

const MODERN_KEX: &[kex::Name] = &[
    kex::CURVE25519,
    kex::CURVE25519_PRE_RFC_8731,
    kex::ECDH_SHA2_NISTP256,
    kex::ECDH_SHA2_NISTP384,
    kex::ECDH_SHA2_NISTP521,
    kex::DH_G14_SHA256,
    kex::DH_G16_SHA512,
    kex::DH_G18_SHA512,
    kex::DH_GEX_SHA256,
];

const LEGACY_KEX: &[kex::Name] = &[kex::DH_G14_SHA1, kex::DH_G1_SHA1, kex::DH_GEX_SHA1];

const MODERN_CIPHERS: &[cipher::Name] = &[
    cipher::AES_128_GCM,
    cipher::AES_256_GCM,
    cipher::AES_128_CTR,
    cipher::AES_192_CTR,
    cipher::AES_256_CTR,
    cipher::CHACHA20_POLY1305,
];

const LEGACY_CIPHERS: &[cipher::Name] = &[
    cipher::AES_128_CBC,
    cipher::AES_256_CBC,
    cipher::TRIPLE_DES_CBC,
];

const MODERN_MAC: &[mac::Name] = &[
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA1_ETM,
    mac::HMAC_SHA256,
    mac::HMAC_SHA512,
    mac::HMAC_SHA1,
];

const LEGACY_MAC: &[mac::Name] = &[
    mac::HMAC_SHA256_ETM,
    mac::HMAC_SHA512_ETM,
    mac::HMAC_SHA256,
    mac::HMAC_SHA512,
    mac::HMAC_SHA1_ETM,
    mac::HMAC_SHA1,
    mac::HMAC_MD5,
];

impl Settings {
    pub(super) fn preferred(&self) -> Result<Preferred, String> {
        let default = Overrides::default();
        let overrides = self.algorithm_overrides.as_ref().unwrap_or(&default);
        let legacy = self.legacy_algorithms.unwrap_or(false);
        let mut exchanges = category("key exchange", &overrides.kex, || {
            extended(MODERN_KEX, LEGACY_KEX, legacy)
        })?;
        // Extensions are capabilities, not selectable key exchanges.
        exchanges.extend([
            kex::EXTENSION_SUPPORT_AS_CLIENT,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
        ]);
        let ciphers = category("cipher", &overrides.cipher, || {
            extended(MODERN_CIPHERS, LEGACY_CIPHERS, legacy)
        })?;
        let macs = category("MAC", &overrides.hmac, || {
            if legacy { LEGACY_MAC } else { MODERN_MAC }.to_vec()
        })?;
        let compress = category("compression", &overrides.compress, || {
            vec![compression::NONE]
        })?;
        let (mut key, mut host_key_certificates) = host_keys(&overrides.server_host_key, legacy)?;
        if self.skip_ecdsa_host_key {
            key.retain(|algorithm| !matches!(algorithm, Algorithm::Ecdsa { .. }));
            host_key_certificates.retain(|algorithm| !matches!(algorithm, Algorithm::Ecdsa { .. }));
            if key.is_empty() && host_key_certificates.is_empty() {
                return Err("Skipping ECDSA leaves no SSH host-key algorithm".into());
            }
        }
        Ok(Preferred {
            kex: Cow::Owned(exchanges),
            key: Cow::Owned(key),
            host_key_certificates: Cow::Owned(host_key_certificates),
            cipher: Cow::Owned(ciphers),
            mac: Cow::Owned(macs),
            compression: Cow::Owned(compress),
        })
    }
}

fn extended<T: Copy>(modern: &[T], legacy: &[T], enabled: bool) -> Vec<T> {
    let mut algorithms = modern.to_vec();
    if enabled {
        algorithms.extend_from_slice(legacy);
    }
    algorithms
}

fn category<T>(
    category: &str,
    names: &[String],
    default: impl FnOnce() -> Vec<T>,
) -> Result<Vec<T>, String>
where
    for<'a> T: TryFrom<&'a str>,
{
    if names.is_empty() {
        return Ok(default());
    }
    names
        .iter()
        .map(|name| {
            let name = name.trim();
            if name == "clear" || name == "none" && category != "compression" {
                return Err(format!("Unsupported SSH {category} algorithm: {name}"));
            }
            T::try_from(name).map_err(|_| format!("Unsupported SSH {category} algorithm: {name}"))
        })
        .collect()
}

fn host_keys(names: &[String], legacy: bool) -> Result<(Vec<Algorithm>, Vec<Algorithm>), String> {
    if names.is_empty() {
        let mut keys = Preferred::DEFAULT.key.to_vec();
        let certificates = keys.clone();
        if legacy {
            keys.push(Algorithm::Dsa);
        }
        return Ok((keys, certificates));
    }
    let mut keys = Vec::new();
    let mut certificates = Vec::new();
    for name in names {
        let name = name.trim();
        let certified = name.strip_suffix("-cert-v01@openssh.com");
        let parsed = Algorithm::new(certified.unwrap_or(name));
        let algorithm = parsed
            .ok()
            .filter(|algorithm| {
                matches!(
                    algorithm,
                    Algorithm::Ed25519
                        | Algorithm::Ecdsa { .. }
                        | Algorithm::Rsa { .. }
                        | Algorithm::Dsa
                )
            })
            .ok_or_else(|| format!("Unsupported SSH host-key algorithm: {name}"))?;
        if certified.is_some() {
            certificates.push(algorithm);
        } else {
            keys.push(algorithm);
        }
    }
    Ok((keys, certificates))
}
