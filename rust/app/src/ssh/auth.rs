#[cfg(windows)]
mod fido;
pub(crate) mod keyboard;
pub(crate) mod keys;
pub(in crate::ssh) mod prompts;
pub(crate) mod totp;

use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::client::{self, AuthResult};
use russh::keys::key::PrivateKeyWithHashAlg;
use russh::{MethodKind, MethodSet};
use tauri::WebviewWindow;
use tauri::ipc::Channel as RendererChannel;
use tokio::time::timeout;

use super::agent::authentication::Authentication;
use super::{HostVerifier, SshOptions, TerminalEvent, message};

pub(super) struct AuthUi<'a> {
    pub window: &'a WebviewWindow,
    pub output: &'a RendererChannel<TerminalEvent>,
    pub options: &'a SshOptions,
    pub scope: &'static str,
    pub banner: &'a Mutex<String>,
    pub network_timeout: Duration,
    pub progress: &'a super::route::HopProgress<'a>,
    pub configured_credential_only: bool,
}

pub(super) enum Outcome {
    Authenticated,
    RetryKeyboardFirst,
}

async fn with_timeout<T>(
    duration: Duration,
    operation: impl Future<Output = Result<T, russh::Error>>,
) -> Result<T, String> {
    timeout(duration, operation)
        .await
        .map_err(|_| "SSH authentication timed out waiting for the server")?
        .map_err(message)
}

async fn public_key(
    connection: &mut client::Handle<HostVerifier>,
    ui: &AuthUi<'_>,
    credential: keys::Credential,
    methods: MethodSet,
) -> Result<AuthResult, String> {
    #[cfg(windows)]
    if matches!(
        credential.private.algorithm(),
        russh::keys::Algorithm::SkEd25519 | russh::keys::Algorithm::SkEcdsaSha2NistP256
    ) {
        return match fido::authenticate(connection, ui, credential).await {
            Ok(result) => Ok(result),
            Err(fido::Error::UsePassword) => Ok(AuthResult::Failure {
                remaining_methods: without_key(methods),
                partial_success: false,
            }),
            Err(error) => Err(error.to_string()),
        };
    }
    #[cfg(not(windows))]
    let _ = methods;
    let hash = with_timeout(ui.network_timeout, connection.best_supported_rsa_hash())
        .await?
        .flatten();
    let key = PrivateKeyWithHashAlg::new(Arc::new(credential.private), hash);
    let username = &ui.options.username;
    if let Some(certificate) = credential.certificate {
        with_timeout(
            ui.network_timeout,
            connection.authenticate_openssh_cert(username, key, certificate),
        )
        .await
    } else {
        with_timeout(
            ui.network_timeout,
            connection.authenticate_publickey(username, key),
        )
        .await
    }
}

pub(super) async fn negotiate(
    connection: &mut client::Handle<HostVerifier>,
    ui: &AuthUi<'_>,
    keyboard_first: bool,
) -> Result<Outcome, String> {
    let options = ui.options;
    let username = &options.username;
    let method = options.auth_method.as_deref().unwrap_or("auto");
    let mut keys = keys::Keys::new(options, method);
    let mut agent = Authentication::new(options, method);
    let mut password = options
        .password
        .as_deref()
        .filter(|password| !password.is_empty());
    let mut reply =
        with_timeout(ui.network_timeout, connection.authenticate_none(username)).await?;
    let mut completed_factor = false;
    let mut keyboard = keyboard::Conversation::default();
    let mut keyboard_attempts = 0;
    let mut keyboard_available = true;
    loop {
        let (methods, partial) = match reply {
            AuthResult::Success => return Ok(Outcome::Authenticated),
            AuthResult::Failure {
                remaining_methods,
                partial_success,
            } => (remaining_methods, partial_success),
        };
        completed_factor |= partial;
        if partial {
            keyboard_available = true;
        }
        let accepts_keys = methods.contains(&MethodKind::PublicKey);
        let can_offer_agent = accepts_keys
            && agent.available()
            && (!ui.configured_credential_only || options.use_ssh_agent == Some(true));
        let can_offer_key = accepts_keys && keys.explicit();
        let can_offer_default_key =
            accepts_keys && !ui.configured_credential_only && keys.defaults();
        let can_offer_password = methods.contains(&MethodKind::Password) && password.is_some();
        let can_offer_keyboard = keyboard_available
            && keyboard_attempts < 3
            && methods.contains(&MethodKind::KeyboardInteractive);
        let prefer_keyboard = keyboard_first
            || completed_factor
            || (options.requires_mfa == Some(true)
                && !can_offer_key
                && !(can_offer_agent && options.use_ssh_agent == Some(true)));
        reply = if can_offer_keyboard
            && (prefer_keyboard
                || !can_offer_agent
                    && !can_offer_key
                    && !can_offer_password
                    && !can_offer_default_key)
        {
            ui.progress.emit("auth-attempt", Some("keyboard-interactive"));
            keyboard_attempts += 1;
            let filled = keyboard.filled_password;
            let result = keyboard.attempt(connection, ui, completed_factor).await?;
            // A wrong cached first answer gets one interactive attempt without replaying it.
            keyboard_available = !filled && keyboard.filled_password;
            result
        } else if can_offer_agent {
            ui.progress.emit("auth-attempt", Some("SSH agent"));
            let Some(reply_from_agent) =
                agent.next(connection, options, ui.network_timeout).await?
            else {
                reply = AuthResult::Failure {
                    remaining_methods: methods,
                    partial_success: false,
                };
                continue;
            };
            reply_from_agent
        } else if can_offer_key {
            ui.progress.emit("auth-attempt", Some("public key"));
            let Some(key) = keys.next_explicit(ui).await? else {
                reply = AuthResult::Failure {
                    remaining_methods: methods,
                    partial_success: false,
                };
                continue;
            };
            public_key(connection, ui, key, methods).await?
        } else if can_offer_password {
            ui.progress.emit("auth-attempt", Some("password"));
            let password = password.take().unwrap();
            let result = with_timeout(
                ui.network_timeout,
                connection.authenticate_password(username, password),
            )
            .await?;
            if !keyboard_first
                && keyboard_attempts == 0
                && methods.contains(&MethodKind::KeyboardInteractive)
                && let AuthResult::Failure {
                    remaining_methods,
                    partial_success: false,
                } = &result
                && !remaining_methods.contains(&MethodKind::KeyboardInteractive)
            {
                return Ok(Outcome::RetryKeyboardFirst);
            }
            result
        } else if can_offer_default_key {
            ui.progress.emit("auth-attempt", Some("default public key"));
            let Some(key) = keys.next_default(ui).await? else {
                reply = AuthResult::Failure {
                    remaining_methods: without_key(methods),
                    partial_success: false,
                };
                continue;
            };
            public_key(connection, ui, key, methods).await?
        } else {
            return Err(agent
                .failure()
                .unwrap_or("SSH authentication failed")
                .into());
        };
    }
}

fn without_key(mut methods: MethodSet) -> MethodSet {
    methods.remove(MethodKind::PublicKey);
    methods
}
