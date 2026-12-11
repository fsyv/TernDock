use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use russh::client::{self, AuthResult};
use russh::keys::agent::AgentIdentity;
use russh::keys::ssh_key::encoding::Encode;
use russh::keys::{HashAlg, PrivateKey, ssh_key};
use russh::{SendError, Signer};
use tauri::{Manager, WebviewWindow};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;
use zeroize::{Zeroize, Zeroizing};

use super::{AuthUi, keys::Credential};
use crate::app_lock::AppLock;
use crate::ssh::HostVerifier;
use crate::ssh::keygen::fido::{Answer, Operation, PromptView, Prompts, prompt};

// Native OpenSSH's ssh-sk-helper protocol. The helper owns the platform/device UI.
const VERSION: u8 = 5;
const SIGN: u32 = 1;
const ERROR: u32 = 0;
const WRONG_PIN: u32 = 43;
const DEVICE_NOT_FOUND: u32 = 60;
const MAX_REPLY: u32 = 16 * 1024;
const PROMPT_TIMEOUT: Duration = Duration::from_secs(180);
const DEVICE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug)]
pub(super) enum Error {
    Cancelled,
    UsePassword,
    Timeout,
    Helper(u32),
    Failed(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Cancelled => f.write_str("Security key authentication cancelled."),
            Self::UsePassword => f.write_str("Use the configured SSH password"),
            Self::Timeout => f.write_str("Security key operation timed out"),
            Self::Helper(code) => write!(f, "OpenSSH security key helper returned error {code}"),
            Self::Failed(message) => f.write_str(message),
        }
    }
}

impl From<SendError> for Error {
    fn from(_: SendError) -> Self {
        Self::Failed("The SSH authentication session has ended".into())
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Failed(error.to_string())
    }
}

struct HardwareKey<'a> {
    window: &'a WebviewWindow,
    private: PrivateKey,
    key_name: &'a str,
    allow_password_fallback: bool,
}

impl Signer for HardwareKey<'_> {
    type Error = Error;

    async fn auth_sign(
        &mut self,
        key: &AgentIdentity,
        _: Option<HashAlg>,
        mut packet: Vec<u8>,
    ) -> Result<Vec<u8>, Self::Error> {
        if key.public_key().key_data() != self.private.public_key().key_data() {
            return Err(Error::Failed(
                "The SSH security key identity changed".into(),
            ));
        }
        let prompts = self.window.state::<Prompts>();
        let operation = Operation::start(&prompts, self.window);
        self.window
            .state::<AppLock>()
            .require_unlocked()
            .map_err(Error::Failed)?;
        loop {
            let mut result = self.sign(&prompts, &operation.cancel, &packet, "").await;
            let mut pin_sent = false;
            if matches!(result, Err(Error::Helper(WRONG_PIN))) {
                let pin = self
                    .ask(
                        &prompts,
                        &operation.cancel,
                        PromptView {
                            kind: "pin",
                            message: "Enter PIN and confirm user presence",
                            ..Default::default()
                        },
                    )
                    .await?
                    .ok_or(Error::Cancelled)?;
                pin_sent = true;
                result = self.sign(&prompts, &operation.cancel, &packet, &pin).await;
            }
            let reason = match result {
                Ok(signature) => {
                    ssh_string(&signature, &mut packet)?;
                    return Ok(packet);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(Error::Timeout) => "timeout",
                Err(Error::Helper(DEVICE_NOT_FOUND)) => "device-unavailable",
                Err(Error::Helper(WRONG_PIN)) if pin_sent => "pin-failed",
                Err(_) => "failed",
            };
            let action = self
                .ask(
                    &prompts,
                    &operation.cancel,
                    PromptView {
                        kind: "recovery",
                        recovery: Some(reason),
                        allow_password_fallback: self.allow_password_fallback,
                        ..Default::default()
                    },
                )
                .await?;
            match action.as_deref().map(String::as_str) {
                Some("retry") => {}
                Some("fallback") if self.allow_password_fallback => return Err(Error::UsePassword),
                _ => return Err(Error::Cancelled),
            }
        }
    }
}

impl HardwareKey<'_> {
    async fn sign(
        &self,
        prompts: &Prompts,
        cancel: &CancellationToken,
        packet: &[u8],
        pin: &str,
    ) -> Result<Vec<u8>, Error> {
        let (_visible, _) = prompt(
            prompts,
            self.window,
            PromptView {
                kind: "touch",
                key_name: self.key_name,
                notification: true,
                ..Default::default()
            },
        )?;
        tokio::select! {
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = timeout(DEVICE_TIMEOUT, helper(&self.private, packet, pin)) => {
                result.map_err(|_| Error::Timeout)?
            }
        }
    }

    async fn ask(
        &self,
        prompts: &Prompts,
        cancel: &CancellationToken,
        mut view: PromptView<'_>,
    ) -> Result<Answer, Error> {
        view.key_name = self.key_name;
        let (_visible, answer) = prompt(prompts, self.window, view)?;
        tokio::select! {
            _ = cancel.cancelled() => Err(Error::Cancelled),
            result = timeout(PROMPT_TIMEOUT, answer) => match result {
                Ok(Ok(answer)) => Ok(answer),
                _ => Err(Error::Cancelled),
            }
        }
    }
}

pub(super) async fn authenticate(
    connection: &mut client::Handle<HostVerifier>,
    ui: &AuthUi<'_>,
    credential: Credential,
) -> Result<AuthResult, Error> {
    let public = credential.private.public_key().clone();
    let mut signer = HardwareKey {
        window: ui.window,
        private: credential.private,
        key_name: ui
            .options
            .extra
            .get("keyLabel")
            .and_then(serde_json::Value::as_str)
            .unwrap_or_default(),
        allow_password_fallback: ui
            .options
            .password
            .as_ref()
            .is_some_and(|text| !text.is_empty()),
    };
    let call = async {
        if let Some(certificate) = credential.certificate {
            connection
                .authenticate_certificate_with(&ui.options.username, certificate, None, &mut signer)
                .await
        } else {
            connection
                .authenticate_publickey_with(&ui.options.username, public, None, &mut signer)
                .await
        }
    };
    timeout(ui.network_timeout.saturating_add(PROMPT_TIMEOUT), call)
        .await
        .map_err(|_| Error::Timeout)?
}

fn helper_path() -> io::Result<PathBuf> {
    if let Some(configured) = std::env::var_os("SSH_SK_HELPER").filter(|value| !value.is_empty()) {
        let path = PathBuf::from(configured);
        if path.is_absolute()
            && path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Ok(path);
        }
        return Err(io::Error::other(
            "SSH_SK_HELPER must name an absolute executable path",
        ));
    }
    const NAME: &str = "ssh-sk-helper.exe";
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join(NAME))
        .chain(std::env::var_os("SystemRoot").map(|root| {
            PathBuf::from(root)
                .join("System32")
                .join("OpenSSH")
                .join(NAME)
        }))
        .find(|file| file.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "OpenSSH ssh-sk-helper.exe was not found",
            )
        })
}

async fn helper(key: &PrivateKey, data: &[u8], pin: &str) -> Result<Vec<u8>, Error> {
    let provider = std::env::var("SSH_SK_PROVIDER").unwrap_or_else(|_| "internal".into());
    let mut request = sign_request(key, data, &provider, pin)?;
    let mut child = tokio::process::Command::new(helper_path()?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| io::Error::other("Missing helper input"))?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("Missing helper output"))?;
    stdin.write_all(&request).await?;
    request.zeroize();
    drop(stdin);
    let size = stdout.read_u32().await?;
    if !(5..=MAX_REPLY).contains(&size) {
        return Err(io::Error::other("Invalid OpenSSH security key response length").into());
    }
    let mut payload = vec![0; size as usize];
    stdout.read_exact(&mut payload).await?;
    if !child.wait().await?.success() {
        return Err(io::Error::other("OpenSSH security key helper exited unexpectedly").into());
    }
    parse_reply(&payload, key.algorithm())
}

fn sign_request(
    key: &PrivateKey,
    data: &[u8],
    provider: &str,
    pin: &str,
) -> Result<Zeroizing<Vec<u8>>, Error> {
    let mut key_bytes = Zeroizing::new(Vec::new());
    key.key_data()
        .encode(&mut *key_bytes)
        .map_err(|error| Error::Failed(error.to_string()))?;
    let mut frame = Zeroizing::new(vec![0; 4]);
    frame.push(VERSION);
    frame.extend_from_slice(&SIGN.to_be_bytes());
    frame.push(0); // log-on-stderr
    frame.extend_from_slice(&0_u32.to_be_bytes()); // log level
    ssh_string(&key_bytes, &mut frame)?;
    ssh_string(provider.as_bytes(), &mut frame)?;
    ssh_string(data, &mut frame)?;
    ssh_string(b"", &mut frame)?; // requested algorithm
    frame.extend_from_slice(&0_u32.to_be_bytes()); // compatibility flags
    ssh_string(pin.as_bytes(), &mut frame)?;
    let size = (frame.len() - 4) as u32;
    frame[..4].copy_from_slice(&size.to_be_bytes());
    Ok(frame)
}

fn ssh_string(bytes: &[u8], output: &mut Vec<u8>) -> io::Result<()> {
    let size = u32::try_from(bytes.len()).map_err(io::Error::other)?;
    output.extend_from_slice(&size.to_be_bytes());
    output.extend_from_slice(bytes);
    Ok(())
}

fn parse_reply(bytes: &[u8], algorithm: ssh_key::Algorithm) -> Result<Vec<u8>, Error> {
    let invalid = || io::Error::other("Invalid OpenSSH security key response");
    let [version, kind @ ..] = bytes else {
        return Err(invalid().into());
    };
    let (kind, body) = kind.split_first_chunk::<4>().ok_or_else(invalid)?;
    let (len_or_error, value) = body.split_first_chunk::<4>().ok_or_else(invalid)?;
    let len_or_error = u32::from_be_bytes(*len_or_error);
    if *version != VERSION {
        return Err(invalid().into());
    }
    match u32::from_be_bytes(*kind) {
        ERROR if value.is_empty() && len_or_error > 0 => Err(Error::Helper(len_or_error)),
        SIGN if value.len() == len_or_error as usize => {
            let reported = ssh_key::Signature::try_from(value).map_err(|_| invalid())?;
            if reported.algorithm() != algorithm {
                return Err(invalid().into());
            }
            Ok(value.to_vec())
        }
        _ => Err(invalid().into()),
    }
}
