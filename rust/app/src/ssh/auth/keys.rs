use std::borrow::Cow;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use russh::keys::{Certificate, Error, PrivateKey, decode_secret_key, ssh_key};
use serde_json::{Value, json};
use tauri::WebviewWindow;
use tokio::fs;
use tokio::io::AsyncReadExt;

use super::{AuthUi, prompts};
use crate::ssh::SshOptions;
use crate::terminal::TerminalEvent;

const MAX_KEY_FILE: u64 = 1024 * 1024;

pub(super) struct Credential {
    pub private: PrivateKey,
    pub certificate: Option<Certificate>,
}

pub(super) struct Keys<'a> {
    inline: Option<&'a str>,
    file_paths: std::slice::Iter<'a, String>,
    certificate: Option<&'a str>,
    requires_certificate: bool,
    search_defaults: bool,
    plain_defaults: VecDeque<PathBuf>,
    locked_defaults: VecDeque<PathBuf>,
}

impl<'a> Keys<'a> {
    pub fn new(options: &'a SshOptions, method: &str) -> Self {
        let enabled = method != "password";
        Self {
            inline: options
                .private_key
                .as_deref()
                .filter(|key| enabled && !key.is_empty()),
            file_paths: if enabled {
                options.identity_file_paths.iter()
            } else {
                [].iter()
            },
            certificate: options
                .certificate
                .as_deref()
                .filter(|cert| !cert.trim().is_empty()),
            requires_certificate: method == "certificate",
            search_defaults: method == "auto"
                && options.extra.get("keyId").and_then(Value::as_str).is_none()
                && options.identities_only != Some(true),
            plain_defaults: VecDeque::new(),
            locked_defaults: VecDeque::new(),
        }
    }

    pub fn explicit(&self) -> bool {
        self.inline.is_some() || self.file_paths.len() > 0
    }

    pub fn defaults(&self) -> bool {
        self.search_defaults || !self.plain_defaults.is_empty() || !self.locked_defaults.is_empty()
    }

    pub async fn next_explicit(&mut self, ui: &AuthUi<'_>) -> Result<Option<Credential>, String> {
        if let Some(data) = self.inline.take() {
            let name = ui
                .options
                .extra
                .get("keyLabel")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .unwrap_or(&ui.options.hostname);
            let prompt_path = format!("SSH key for {name}");
            let identity = KeyLabel {
                name: name.into(),
                original: &prompt_path,
                resolved: &prompt_path,
                id: ui.options.extra.get("keyId").and_then(Value::as_str),
                stored_phrase: ui.options.passphrase.as_deref(),
                inline: true,
            };
            if let Some(private) = decode_key(ui, Arc::from(data), identity).await? {
                return credential(
                    private,
                    self.certificate.map(str::to_owned),
                    self.requires_certificate,
                )
                .map(Some);
            }
        }

        for path in self.file_paths.by_ref() {
            let expanded = crate::shell::expand_home(path);
            let Ok(data) = read_key_file(&expanded).await else {
                continue;
            };
            if let Some(private) = load_file(ui, path, &expanded, Arc::from(data), true).await? {
                let certificate = if let Some(configured) = self.certificate {
                    Some(configured.to_owned())
                } else if self.requires_certificate {
                    adjacent_certificate(&expanded).await
                } else {
                    None
                };
                return credential(private, certificate, self.requires_certificate).map(Some);
            }
        }
        Ok(None)
    }

    pub async fn next_default(&mut self, ui: &AuthUi<'_>) -> Result<Option<Credential>, String> {
        if std::mem::take(&mut self.search_defaults) {
            self.plain_defaults = default_paths().await;
        }
        while let Some(path) = self.plain_defaults.pop_front() {
            let Ok(data) = read_key_file(&path).await else {
                continue;
            };
            let data = Arc::<str>::from(data);
            match decode(data, None).await? {
                Ok(private) => return credential(private, None, false).map(Some),
                Err(error) if needs_passphrase(&error) => self.locked_defaults.push_back(path),
                Err(_) => {}
            }
        }
        while let Some(path) = self.locked_defaults.pop_front() {
            let Ok(data) = read_key_file(&path).await else {
                continue;
            };
            if let Some(private) =
                load_file(ui, &path.to_string_lossy(), &path, Arc::from(data), false).await?
            {
                return credential(private, None, false).map(Some);
            }
        }
        Ok(None)
    }
}

fn credential(
    private: PrivateKey,
    certificate: Option<String>,
    expected_certificate: bool,
) -> Result<Credential, String> {
    let certificate = certificate
        .map(|data| {
            Certificate::from_openssh(data.trim())
                .map_err(|err| format!("Invalid SSH certificate: {err}"))
        })
        .transpose()?;
    if let Some(cert) = &certificate {
        if cert.public_key() != private.public_key().key_data() {
            return Err("The SSH certificate does not match the selected private key".into());
        }
    } else if expected_certificate {
        return Err("A certificate is required for the selected SSH key".into());
    }
    Ok(Credential {
        private,
        certificate,
    })
}

async fn adjacent_certificate(path: &Path) -> Option<String> {
    let mut name = path.as_os_str().to_owned();
    name.push("-cert.pub");
    read_key_file(Path::new(&name)).await.ok()
}

pub(in crate::ssh) async fn read_key_file(path: &Path) -> std::io::Result<String> {
    let detected = fs::metadata(path).await?;
    if !detected.is_file() || detected.len() > MAX_KEY_FILE {
        return Err(std::io::Error::other("Invalid SSH key file"));
    }
    let mut data = String::new();
    let file = fs::File::open(path).await?;
    file.take(MAX_KEY_FILE + 1)
        .read_to_string(&mut data)
        .await?;
    if data.len() as u64 > MAX_KEY_FILE {
        return Err(std::io::Error::other("SSH key file is too large"));
    }
    Ok(data)
}

pub(in crate::ssh) async fn default_paths() -> VecDeque<PathBuf> {
    let Some(home) = dirs::home_dir() else {
        return VecDeque::new();
    };
    let directory = home.join(".ssh");
    let Ok(mut entries) = fs::read_dir(&directory).await else {
        return VecDeque::new();
    };
    let mut names = Vec::new();
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if name.strip_prefix("id_").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        }) {
            names.push(name);
        }
    }
    names.sort_by(|left, right| {
        let preferred = |name: &str| {
            ["id_ed25519", "id_ecdsa", "id_rsa"]
                .iter()
                .position(|key| *key == name)
                .unwrap_or(3)
        };
        preferred(left)
            .cmp(&preferred(right))
            .then_with(|| left.cmp(right))
    });
    names.into_iter().map(|name| directory.join(name)).collect()
}

struct KeyLabel<'a> {
    name: String,
    original: &'a str,
    resolved: &'a str,
    id: Option<&'a str>,
    stored_phrase: Option<&'a str>,
    inline: bool,
}

async fn load_file(
    ui: &AuthUi<'_>,
    original: &str,
    path: &Path,
    data: Arc<str>,
    explicit: bool,
) -> Result<Option<PrivateKey>, String> {
    let resolved = path.to_string_lossy();
    let name = path
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
    let id = explicit
        .then(|| ui.options.extra.get("keyId").and_then(Value::as_str))
        .flatten();
    decode_key(
        ui,
        data,
        KeyLabel {
            name,
            original,
            resolved: &resolved,
            id,
            stored_phrase: if explicit {
                ui.options.passphrase.as_deref()
            } else {
                None
            },
            inline: false,
        },
    )
    .await
}

fn needs_passphrase(error: &Error) -> bool {
    match error {
        Error::KeyIsEncrypted | Error::SshKey(ssh_key::Error::Encrypted) => true,
        Error::SshKey(ssh_key::Error::Ppk(error)) => {
            error.to_string() == "private key is encrypted"
        }
        _ => false,
    }
}

async fn decode(
    data: Arc<str>,
    passphrase: Option<String>,
) -> Result<Result<PrivateKey, Error>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let content = data.trim_start_matches('\u{feff}').trim();
        let content = if content.starts_with("-----BEGIN ") && content.contains("\\n") {
            Cow::Owned(content.replace("\\r\\n", "\n").replace("\\n", "\n"))
        } else {
            Cow::Borrowed(content)
        };
        decode_secret_key(&content, passphrase.as_deref())
    })
    .await
    .map_err(crate::ssh::message)
}

async fn decode_key(
    ui: &AuthUi<'_>,
    data: Arc<str>,
    key: KeyLabel<'_>,
) -> Result<Option<PrivateKey>, String> {
    match decode(Arc::clone(&data), None).await? {
        Ok(private) => return Ok(Some(private)),
        Err(error) if !needs_passphrase(&error) => {
            return if key.inline {
                Err(format!(
                    "Selected SSH key \"{}\" could not be read: {error}",
                    key.name
                ))
            } else {
                Ok(None)
            };
        }
        Err(_) => {}
    }
    let mut answer = key
        .stored_phrase
        .filter(|value| !value.is_empty() && !value.starts_with("enc:v1:"))
        .map(str::to_owned);
    let mut invalid = false;
    loop {
        let phrase = if let Some(stored) = answer.take() {
            stored
        } else {
            match prompts::request(
                ui,
                prompts::Kind::Passphrase,
                json!({
                    "keyPath": key.resolved, "keyName": key.name, "passphraseInvalid": invalid,
                }),
            )
            .await?
            {
                prompts::Reply::Passphrase(phrase) => phrase,
                prompts::Reply::Skip => return Ok(None),
                _ => return Err("Passphrase entry cancelled".into()),
            }
        };
        if let Ok(private) = decode(Arc::clone(&data), Some(phrase)).await? {
            return Ok(Some(private));
        }
        invalid = true;
        let paths = if key.original == key.resolved {
            vec![key.resolved]
        } else {
            vec![key.original, key.resolved]
        };
        let _ = ui.output.send(TerminalEvent::PassphraseAuthFailed {
            request: json!({
                "keyPaths": paths,
                "keyIds": key.id.into_iter().collect::<Vec<_>>(),
            }),
        });
    }
}

#[tauri::command]
pub fn respond_passphrase(
    window: WebviewWindow,
    request_id: &str,
    passphrase: String,
    cancelled: bool,
    skipped: bool,
) -> Value {
    let reply = if cancelled {
        prompts::Reply::Cancel
    } else if skipped || passphrase.is_empty() {
        prompts::Reply::Skip
    } else {
        prompts::Reply::Passphrase(passphrase)
    };
    prompts::respond(window, request_id, true, reply)
}
