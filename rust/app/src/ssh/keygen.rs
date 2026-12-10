use russh::keys::{PrivateKey, ssh_key};
use serde::{Deserialize, Serialize};
use ssh_key::{Algorithm, EcdsaCurve, LineEnding, private::RsaKeypair};
use tauri::{Manager, WebviewWindow};

#[cfg(windows)]
pub(crate) mod fido;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    #[serde(rename = "type", default)]
    kind: String,
    bits: Option<usize>,
    comment: Option<String>,
    #[cfg(windows)]
    #[serde(default)]
    resident: bool,
    #[cfg(windows)]
    #[serde(default)]
    verify_required: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase", untagged)]
pub enum Response {
    Generated {
        success: bool,
        #[serde(rename = "privateKey")]
        private_key: String,
        #[serde(rename = "publicKey")]
        public_key: String,
        #[serde(rename = "keyType", skip_serializing_if = "Option::is_none")]
        key_type: Option<&'static str>,
    },
    Failed {
        success: bool,
        error: String,
    },
}

#[tauri::command]
pub async fn generate_key_pair(
    window: WebviewWindow,
    options: Options,
) -> Result<Response, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    #[cfg(windows)]
    let key_type = match options.kind.as_str() {
        "ED25519-SK" => Some("ED25519-SK"),
        "ECDSA-SK" => Some("ECDSA-SK"),
        _ => None,
    };
    #[cfg(not(windows))]
    let key_type: Option<&'static str> = None;
    let result = match key_type {
        #[cfg(windows)]
        Some(key_type) => fido::generate(&window, options, key_type).await,
        _ => tauri::async_runtime::spawn_blocking(move || generate(options))
            .await
            .map_err(|error| error.to_string())?,
    };
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    Ok(match result {
        Ok((private_key, public_key)) => Response::Generated {
            success: true,
            private_key,
            public_key,
            key_type,
        },
        Err(error) => Response::Failed {
            success: false,
            error,
        },
    })
}

fn generate(options: Options) -> Result<(String, String), String> {
    let comment = options
        .comment
        .filter(|text| !text.is_empty())
        .unwrap_or_else(|| "netcatty-generated-key".to_owned());
    let bits = options.bits.filter(|bits| *bits > 0);
    let mut rng = rand::rng();
    let mut key = match options.kind.as_str() {
        "ED25519" => PrivateKey::random(&mut rng, Algorithm::Ed25519),
        "ECDSA" => {
            let curve = match bits.unwrap_or(256) {
                256 => EcdsaCurve::NistP256,
                384 => EcdsaCurve::NistP384,
                521 => EcdsaCurve::NistP521,
                _ => return Err("ECDSA bits must be 256, 384, or 521".into()),
            };
            PrivateKey::random(&mut rng, Algorithm::Ecdsa { curve })
        }
        "ED25519-SK" | "ECDSA-SK" => return Err("FIDO2 key generation is unavailable.".into()),
        _ => {
            let bits = bits.unwrap_or(4096);
            if !(512..=16384).contains(&bits) {
                return Err("Invalid RSA key size".into());
            }
            RsaKeypair::random(&mut rng, bits).map(PrivateKey::from)
        }
    }
    .map_err(|error| error.to_string())?;
    key.set_comment(comment);
    let private_key = key
        .to_openssh(LineEnding::LF)
        .map_err(|error| error.to_string())?;
    let public_key = key
        .public_key()
        .to_openssh()
        .map_err(|error| error.to_string())?;
    Ok((private_key.to_string(), public_key))
}
