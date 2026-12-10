use std::sync::LazyLock;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use regex::Regex;
use ring::hmac;
use russh::client::Prompt;
use serde::{Deserialize, Serialize};
use tauri::Url;

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Config {
    uri: String,
    auto_submit: Option<bool>,
    prompt_pattern: Option<String>,
}

impl Config {
    pub(super) fn uri(&self) -> Option<&str> {
        let uri = self.uri.trim();
        (!uri.is_empty() && !uri.starts_with("enc:v1:")).then_some(uri)
    }

    pub(super) fn auto_code(
        &self,
        prompts: &[Prompt],
        context: &str,
    ) -> Option<(String, Duration)> {
        if self.auto_submit == Some(false)
            || !is_otp_prompt(prompts, context, self.prompt_pattern.as_deref())
        {
            return None;
        }
        let auth = Totp::parse(self.uri()?)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
        let period = u128::from(auth.period) * 1000;
        let remainder = period - now.as_millis() % period;
        let delay = if remainder <= 2000 {
            Duration::from_millis(remainder as u64)
        } else {
            Duration::ZERO
        };
        Some((auth.code((now + delay).as_secs()), delay))
    }
}

fn is_otp_prompt(prompts: &[Prompt], context: &str, extra: Option<&str>) -> bool {
    let [prompt] = prompts else {
        return false;
    };
    static EXCLUDED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)SMS|EMAIL|RADIUS|PASSKEY|MFA_CUSTOM|短信|邮件|郵件|Option>|\[Y/n\]")
            .unwrap()
    });
    let text = &prompt.prompt;
    if EXCLUDED.is_match(context) || EXCLUDED.is_match(text) {
        return false;
    }
    if let Some(pattern) = extra.map(str::trim).filter(|pattern| {
        !pattern.is_empty()
            && pattern.encode_utf16().count() <= 200
            && text.encode_utf16().count() <= 1024
    }) && Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(text))
    {
        return true;
    }
    matches!(
        text.trim_end(),
        "[OTP Code]:" | "[MFA auth]:" | "Verification code:"
    )
}

struct Totp {
    key: hmac::Key,
    digits: u32,
    period: u32,
}

impl Totp {
    fn parse(uri: &str) -> Option<Self> {
        let mut algorithm = hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY;
        let mut digits = 6;
        let mut period = 30;
        let secret = if uri.contains(':') {
            let uri = Url::parse(uri).ok()?;
            if uri.scheme() != "otpauth"
                || !uri
                    .host_str()
                    .is_some_and(|host| host.eq_ignore_ascii_case("totp"))
            {
                return None;
            }
            let params: Vec<_> = uri.query_pairs().collect();
            let param = |name: &str| {
                params
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_ref())
            };
            if let Some(name) = param("algorithm").filter(|value| !value.is_empty()) {
                algorithm = match name.replace('-', "").to_ascii_uppercase().as_str() {
                    "SHA1" => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                    "SHA256" => hmac::HMAC_SHA256,
                    "SHA512" => hmac::HMAC_SHA512,
                    _ => return None,
                };
            }
            if let Some(number) = param("digits")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                digits = number.parse().ok()?;
            }
            if let Some(number) = param("period")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                period = number.parse().ok()?;
            }
            base32(param("secret")?)?
        } else {
            base32(uri)?
        };
        if !(10..=128).contains(&secret.len())
            || !(6..=8).contains(&digits)
            || !(1..=300).contains(&period)
        {
            return None;
        }
        Some(Self {
            key: hmac::Key::new(algorithm, &secret),
            digits,
            period,
        })
    }

    fn code(&self, seconds: u64) -> String {
        let counter = seconds / u64::from(self.period);
        let hash = hmac::sign(&self.key, &counter.to_be_bytes());
        let bytes = hash.as_ref();
        let offset = usize::from(bytes[bytes.len() - 1] & 15);
        let value = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) & 0x7fff_ffff;
        format!(
            "{:0width$}",
            value % 10u32.pow(self.digits),
            width = self.digits as usize
        )
    }
}

fn base32(input: &str) -> Option<Vec<u8>> {
    let mut data = Vec::new();
    let mut bits = 0;
    let mut value = 0u32;
    for byte in input.trim_end().trim_end_matches('=').bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let number = match byte.to_ascii_uppercase() {
            b'A'..=b'Z' => byte.to_ascii_uppercase() - b'A',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return None,
        };
        value = (value << 5) | u32::from(number);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            data.push((value >> bits) as u8);
            if data.len() > 128 {
                return None;
            }
        }
    }
    Some(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_the_standard_time_vector_and_skips_non_totp_prompts() {
        let auth =
            Totp::parse("otpauth://totp/Example?secret=GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ&digits=8")
                .unwrap();
        assert_eq!(auth.code(59), "94287082");
        let prompt = [Prompt {
            prompt: "Verification code:".into(),
            echo: false,
        }];
        assert!(is_otp_prompt(&prompt, "", None));
        assert!(!is_otp_prompt(
            &prompt,
            "Use the code delivered by SMS",
            Some(".*")
        ));
        assert!(!is_otp_prompt(&[], "", Some(".*")));
    }
}
