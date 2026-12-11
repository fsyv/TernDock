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
    algorithm: &'static str,
    digits: u32,
    period: u32,
    uri: String,
    issuer: String,
    label: String,
}

impl Totp {
    fn parse(uri: &str) -> Option<Self> {
        Self::parse_input(uri).ok()
    }

    fn parse_input(uri: &str) -> Result<Self, &'static str> {
        let uri = uri.trim();
        if uri.is_empty() {
            return Err("empty");
        }
        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("otpauth-migration:") {
            return Err("migration");
        }
        let mut algorithm = "SHA1";
        let mut digits = 6;
        let mut period = 30;
        let mut issuer = String::new();
        let mut label = String::new();
        let secret = if lower.starts_with("otpauth:") {
            let uri = Url::parse(uri).map_err(|_| "invalid-uri")?;
            match uri.host_str().map(str::to_ascii_lowercase).as_deref() {
                Some("totp") => {}
                Some("hotp") => return Err("hotp"),
                None | Some("") => return Err("invalid-uri"),
                _ => return Err("unsupported-type"),
            }
            let params: Vec<_> = uri.query_pairs().collect();
            let param = |name: &str| {
                params
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_ref())
            };
            let secret = param("secret")
                .filter(|text| !text.trim().is_empty())
                .ok_or("missing-secret")?;
            let secret = valid_secret(secret)?;
            if let Some(name) = param("algorithm").filter(|value| !value.is_empty()) {
                algorithm = match name.replace('-', "").to_ascii_uppercase().as_str() {
                    "SHA1" => "SHA1",
                    "SHA256" => "SHA256",
                    "SHA512" => "SHA512",
                    _ => return Err("invalid-algorithm"),
                };
            }
            if let Some(number) = param("digits")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                digits = parse_integer(number)
                    .filter(|value| (6..=8).contains(value))
                    .ok_or("invalid-digits")?;
            }
            if let Some(number) = param("period")
                .map(str::trim)
                .filter(|value| !value.is_empty())
            {
                period = parse_integer(number)
                    .filter(|value| (1..=300).contains(value))
                    .ok_or("invalid-period")?;
            }
            let raw_label = uri.path().strip_prefix('/').unwrap_or(uri.path());
            let decoded = percent_encoding::percent_decode_str(raw_label)
                .decode_utf8()
                .map_err(|_| "invalid-uri")?;
            label = decoded.trim().into();
            issuer = param("issuer").unwrap_or_default().trim().into();
            if let Some((prefix, rest)) = label.split_once(':') {
                if issuer.is_empty() {
                    issuer = prefix.trim().into();
                    label = rest.trim().into();
                } else if prefix.to_lowercase() == issuer.to_lowercase() {
                    label = rest.trim().into();
                }
            }
            secret
        } else {
            valid_secret(uri)?
        };
        let hmac_algorithm = match algorithm {
            "SHA256" => hmac::HMAC_SHA256,
            "SHA512" => hmac::HMAC_SHA512,
            _ => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
        };
        let account = if label.is_empty() {
            if issuer.is_empty() {
                "TOTP".into()
            } else {
                issuer.clone()
            }
        } else if issuer.is_empty() || label.starts_with(&format!("{issuer}:")) {
            label.clone()
        } else {
            format!("{issuer}:{label}")
        };
        let encoded_account = encode_component(&account);
        let mut parameters = url::form_urlencoded::Serializer::new(String::new());
        parameters
            .append_pair("secret", &encode_base32(&secret))
            .append_pair("algorithm", algorithm)
            .append_pair("digits", &digits.to_string())
            .append_pair("period", &period.to_string());
        if !issuer.is_empty() {
            parameters.append_pair("issuer", &issuer);
        }
        let uri = format!("otpauth://totp/{encoded_account}?{}", parameters.finish());
        Ok(Self {
            key: hmac::Key::new(hmac_algorithm, &secret),
            algorithm,
            digits,
            period,
            uri,
            issuer,
            label,
        })
    }

    fn preview(&self) -> serde_json::Value {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        serde_json::json!({"ok": true, "uri": self.uri, "code": self.code(seconds),
            "secondsRemaining": u64::from(self.period) - seconds % u64::from(self.period),
            "period": self.period, "algorithm": self.algorithm, "digits": self.digits,
            "issuer": self.issuer, "label": self.label})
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

fn parse_integer(text: &str) -> Option<u32> {
    let radix = match text.as_bytes().get(..2) {
        Some(b"0x" | b"0X") => Some(16),
        Some(b"0o" | b"0O") => Some(8),
        Some(b"0b" | b"0B") => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        return u32::from_str_radix(&text[2..], radix).ok();
    }
    let value = text.parse::<f64>().ok()?;
    (value.fract() == 0.0 && value >= 0.0 && value <= u32::MAX as f64).then_some(value as u32)
}

fn encode_component(value: &str) -> String {
    use std::fmt::Write;
    let mut result = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            result.push(byte as char);
        } else {
            let _ = write!(result, "%{byte:02X}");
        }
    }
    result
}

fn valid_secret(text: &str) -> Result<Vec<u8>, &'static str> {
    base32(text)
        .filter(|secret| (10..=128).contains(&secret.len()))
        .ok_or("invalid-secret")
}

fn encode_base32(bytes: &[u8]) -> String {
    const BASE32: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut output = String::new();
    let mut bits = 0;
    let mut value = 0u32;
    for byte in bytes {
        value = value << 8 | u32::from(*byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            output.push(BASE32[(value >> bits & 31) as usize] as char);
        }
    }
    if bits != 0 {
        output.push(BASE32[(value << (5 - bits) & 31) as usize] as char);
    }
    output
}

#[tauri::command]
pub fn preview_totp(
    window: tauri::WebviewWindow,
    payload: serde_json::Value,
) -> Result<serde_json::Value, String> {
    use tauri::Manager;
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let text = payload["text"].as_str().or_else(|| payload["uri"].as_str());
    Ok(
        match text.filter(|text| text.encode_utf16().count() <= 4096) {
            Some(text) => evaluate(text),
            None => serde_json::json!({"ok": false, "error": "invalid"}),
        },
    )
}

fn evaluate(text: &str) -> serde_json::Value {
    match Totp::parse_input(text) {
        Ok(parsed) => parsed.preview(),
        Err(error) => serde_json::json!({"ok": false, "error": error}),
    }
}

#[cfg(windows)]
#[tauri::command]
pub async fn scan_totp_screen(window: tauri::WebviewWindow) -> Result<serde_json::Value, String> {
    use serde_json::json;
    use tauri::Manager;
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let monitors = match window.available_monitors() {
        Ok(monitors) => monitors,
        Err(_) => return Ok(json!({"ok": false, "error": "unavailable"})),
    };
    tauri::async_runtime::spawn_blocking(move || {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let mut capture_count = 0;
        let mut permission_denied = false;
        let mut saw_hotp = false;
        let mut saw_migration = false;
        let mut decoder = quircs::Quirc::default();
        for monitor in &monitors {
            let size = monitor.size();
            let position = monitor.position();
            let mut image = match netcatty_windows_webview::screen_capture::grayscale(
                position.x,
                position.y,
                size.width,
                size.height,
            ) {
                Ok(image) => image,
                Err(error) => {
                    permission_denied |= error.kind() == std::io::ErrorKind::PermissionDenied;
                    continue;
                }
            };
            capture_count += 1;
            for invert in [false, true] {
                if invert {
                    image.iter_mut().for_each(|value| *value = 255 - *value);
                }
                for code in decoder
                    .identify(size.width as usize, size.height as usize, &image)
                    .flatten()
                {
                    let Ok(decoded) = code.decode() else { continue };
                    let Ok(text) = std::str::from_utf8(&decoded.payload) else {
                        continue;
                    };
                    match Totp::parse_input(text) {
                        Ok(totp) => {
                            window
                                .state::<crate::app_lock::AppLock>()
                                .require_unlocked()?;
                            return Ok(totp.preview());
                        }
                        Err("hotp") => saw_hotp = true,
                        Err("migration") => saw_migration = true,
                        Err(_) => {}
                    }
                }
            }
        }
        let error = if saw_hotp {
            "hotp"
        } else if saw_migration {
            "migration"
        } else if capture_count == 0 && permission_denied {
            "screen-permission-denied"
        } else if capture_count == 0 && !monitors.is_empty() {
            "unavailable"
        } else {
            "not-found"
        };
        Ok(json!({"ok": false, "error": error}))
    })
    .await
    .map_err(|error| error.to_string())?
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
