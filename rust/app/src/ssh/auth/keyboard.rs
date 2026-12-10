use std::sync::LazyLock;

use regex::Regex;
use russh::client::{self, KeyboardInteractiveAuthResponse, Prompt};
use serde_json::{Value, json};
use tauri::WebviewWindow;
use tokio::time::sleep;

use super::{AuthUi, prompts, with_timeout};
use crate::ssh::HostVerifier;

const MAX_PROMPTS: usize = 32;

#[tauri::command]
pub fn respond_keyboard_interactive(
    window: WebviewWindow,
    request_id: &str,
    responses: Vec<String>,
    cancelled: bool,
) -> Value {
    let reply = if cancelled {
        prompts::Reply::Cancel
    } else {
        prompts::Reply::Answers(responses)
    };
    prompts::respond(window, request_id, false, reply)
}

#[derive(Default)]
pub(super) struct Conversation {
    pub(super) filled_password: bool,
    sent_nonempty_round: bool,
    totp_submitted: bool,
}

static SECONDARY: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(concat!(
        r"(?i)one[\s-]?time|\botp\b|verification|passcode|\btoken\b|2fa|two[\s-]?factor|",
        r"multi[\s-]?factor|\bmfa\b|second\s+factor|secondary(?:\s+\w+){0,3}\s+passw|",
        r"second(?:\s+\w+){0,3}\s+passw|additional(?:\s+\w+){0,3}\s+passw|re[-\s]?enter\s+passw|",
        r"confirm\s+passw|\bedr\b|duo|动态|一次性|验证码|验证信息|令牌|双因素|多因素|",
        r"短信验证|手机验证|二次|安全密码|挑战码"
    ))
    .unwrap()
});

static PASSWORD: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)passw(or)?d|密\s*码|口\s*令").unwrap());

fn secondary_prompt(prompts: &[Prompt], context: &str) -> bool {
    prompts.len() == 1 && (SECONDARY.is_match(context) || SECONDARY.is_match(&prompts[0].prompt))
}

impl Conversation {
    pub(super) async fn attempt(
        &mut self,
        connection: &mut client::Handle<HostVerifier>,
        ui: &AuthUi<'_>,
        accepted_factor: bool,
    ) -> Result<client::AuthResult, String> {
        let mut reply = with_timeout(
            ui.network_timeout,
            connection.authenticate_keyboard_interactive_start(&ui.options.username, None),
        )
        .await?;
        let mut retry_with_saved_password_rejected = self.filled_password && !accepted_factor;
        for _ in 0..64 {
            match reply {
                KeyboardInteractiveAuthResponse::Success => return Ok(client::AuthResult::Success),
                KeyboardInteractiveAuthResponse::Failure {
                    remaining_methods,
                    partial_success,
                } => {
                    return Ok(client::AuthResult::Failure {
                        remaining_methods,
                        partial_success,
                    });
                }
                KeyboardInteractiveAuthResponse::InfoRequest {
                    name,
                    instructions,
                    prompts,
                } => {
                    let retry = retry_with_saved_password_rejected && !prompts.is_empty();
                    if !prompts.is_empty() {
                        retry_with_saved_password_rejected = false;
                    }
                    let answers = self
                        .answers(ui, name, instructions, prompts, accepted_factor, retry)
                        .await?;
                    reply = with_timeout(
                        ui.network_timeout,
                        connection.authenticate_keyboard_interactive_respond(answers),
                    )
                    .await?;
                }
            }
        }
        Err("Too many SSH authentication prompts".into())
    }

    async fn answers(
        &mut self,
        ui: &AuthUi<'_>,
        name: String,
        instructions: String,
        prompts: Vec<Prompt>,
        accepted_factor: bool,
        retry: bool,
    ) -> Result<Vec<String>, String> {
        if prompts.is_empty() {
            return Ok(Vec::new());
        }
        if prompts.len() > MAX_PROMPTS {
            return Err("Too many prompts in one SSH authentication challenge".into());
        }
        let options = ui.options;
        let context = format!("{name}\n{instructions}");
        let secondary = secondary_prompt(&prompts, &context);
        let password_prompt =
            prompts.len() == 1 && !prompts[0].echo && PASSWORD.is_match(&prompts[0].prompt);
        let initial_secret = !accepted_factor && !self.sent_nonempty_round && !secondary;
        self.sent_nonempty_round = true;
        let password = options
            .password
            .as_deref()
            .filter(|password| !password.is_empty());
        if initial_secret
            && password_prompt
            && let Some(password) = password
        {
            self.filled_password = true;
            return Ok(vec![password.to_owned()]);
        }
        if !self.totp_submitted
            && let Some((code, delay)) = options
                .totp
                .as_ref()
                .and_then(|totp| totp.auto_code(&prompts, &context))
        {
            self.totp_submitted = true;
            sleep(delay).await;
            return Ok(vec![code]);
        }
        let allow_save = initial_secret || (retry && !secondary && password_prompt);
        let saved_password = if initial_secret && (password_prompt || prompts.len() > 1) {
            password
        } else {
            None
        };
        let name = if name.trim().is_empty() {
            options.hostname.clone()
        } else {
            name
        };
        let instructions = dialog_instructions(ui, instructions, &prompts);
        self.prompt(ui, name, instructions, prompts, allow_save, saved_password)
            .await
    }

    async fn prompt(
        &self,
        ui: &AuthUi<'_>,
        name: String,
        instructions: String,
        prompts: Vec<Prompt>,
        allow_save: bool,
        saved_password: Option<&str>,
    ) -> Result<Vec<String>, String> {
        let options = ui.options;
        let count = prompts.len();
        let prompts = prompts
            .into_iter()
            .map(|prompt| json!({ "prompt": prompt.prompt, "echo": prompt.echo }))
            .collect::<Vec<_>>();
        let reply = prompts::request(
            ui,
            prompts::Kind::Keyboard(count),
            json!({
                "hostId": options.host_id, "scope": ui.scope,
                "name": name, "instructions": instructions, "prompts": prompts,
                "allowSavePassword": allow_save, "savedPassword": saved_password,
                "totpUri": options.totp.as_ref().and_then(super::totp::Config::uri),
            }),
        )
        .await?;
        match reply {
            prompts::Reply::Answers(answers) => Ok(answers),
            _ => Err("SSH authentication cancelled".into()),
        }
    }
}

fn dialog_instructions(ui: &AuthUi<'_>, instructions: String, prompts: &[Prompt]) -> String {
    if !instructions.trim().is_empty() {
        return instructions;
    }
    let banner = ui.banner.lock().unwrap();
    if !banner.trim().is_empty() {
        return banner.trim().to_owned();
    }
    if prompts.len() == 1
        && prompts[0]
            .prompt
            .to_ascii_lowercase()
            .contains("secondary authentication password")
    {
        return "为保障主机安全，请输入二次认证密码，如有疑问，请联系xxx，电话xxx。".into();
    }
    instructions
}
