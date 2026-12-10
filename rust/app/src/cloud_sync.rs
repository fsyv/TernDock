pub mod github;
pub mod google;
pub mod onedrive;
pub mod password;
pub mod s3;
pub mod webdav;

use std::error::Error;

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, PercentEncode, utf8_percent_encode};
use reqwest::{Client, RequestBuilder, StatusCode, header};
use serde_json::Value;
use tauri::{Manager, WebviewWindow};

use crate::http_network_proxy::{ClientProfile, NetworkProxy};

const DEFAULT_FILE: &str = "netcatty-vault.json";
const PATH_COMPONENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'!')
    .remove(b'~')
    .remove(b'*')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')');

fn encode_component(text: &str) -> PercentEncode<'_> {
    utf8_percent_encode(text, PATH_COMPONENT)
}

fn file_content(payload: &Value) -> Result<String, String> {
    let content = &payload["syncedFile"];
    if !truthy(content) {
        return Err("Missing syncedFile".into());
    }
    serde_json::to_string_pretty(content).map_err(|error| error.to_string())
}

fn provider_client(window: &WebviewWindow) -> Result<Client, String> {
    window
        .state::<NetworkProxy>()
        .client(ClientProfile::Provider)
}

fn required<'a>(payload: &'a Value, field: &str, message: &str) -> Result<&'a str, String> {
    nonempty(&payload[field]).ok_or_else(|| message.into())
}

fn nonempty(value: &Value) -> Option<&str> {
    value.as_str().filter(|text| !text.trim().is_empty())
}

fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|value| value != 0.0),
        Value::String(value) => !value.is_empty(),
        _ => true,
    }
}

fn excerpt(text: &str, max_utf16: usize) -> &str {
    let mut remaining = max_utf16;
    for (offset, character) in text.char_indices() {
        let Some(next) = remaining.checked_sub(character.len_utf16()) else {
            return &text[..offset];
        };
        remaining = next;
    }
    text
}

fn error_text(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Object(_) => "[object Object]".into(),
        Value::Array(values) => values.iter().map(error_text).collect::<Vec<_>>().join(","),
        _ => value.to_string(),
    }
}

fn expires_at(value: &Value) -> Value {
    let seconds = match value {
        Value::Number(number) => number.as_f64().unwrap_or(0.0),
        Value::String(text) if !text.trim().is_empty() => text.trim().parse().unwrap_or(f64::NAN),
        Value::Bool(true) => 1.0,
        _ => 0.0,
    };
    let timestamp = chrono::Utc::now().timestamp_millis() as f64 + seconds * 1000.0;
    serde_json::json!(timestamp)
}

struct TextResponse {
    status: StatusCode,
    text: String,
}

async fn send(request: RequestBuilder, label: &str, service: &str) -> Result<TextResponse, String> {
    let network_error = |error: reqwest::Error| {
        let error = error.without_url();
        let detail = error
            .source()
            .map(|cause| format!(": {cause}"))
            .unwrap_or_default();
        if service.is_empty() {
            return format!("{error}{detail}");
        }
        format!(
            "{label} network error. Check your network/VPN and whether {service} are reachable. ({error}{detail})"
        )
    };
    let response = request.send().await.map_err(network_error)?;
    let status = response.status();
    let bytes = response.bytes().await.map_err(network_error)?;
    let text =
        String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned();
    Ok(TextResponse { status, text })
}

async fn token_form(
    client: &Client,
    url: &str,
    fields: &[(&str, &str)],
    label: &str,
    service: &str,
    format_error: impl FnOnce(StatusCode, &str, Option<&Value>) -> String,
) -> Result<Value, String> {
    let body = {
        let mut form = url::form_urlencoded::Serializer::new(String::new());
        form.extend_pairs(fields.iter().copied());
        form.finish()
    };
    let request = client
        .post(url)
        .header(header::ACCEPT, "application/json")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(body);
    let TextResponse { status, text } = send(request, label, service).await?;
    let data = serde_json::from_str::<Value>(&text).ok().filter(truthy);
    if !status.is_success() {
        return Err(format_error(status, &text, data.as_ref()));
    }
    data.ok_or_else(|| format!("{label} invalid JSON: {}", excerpt(&text, 200)))
}

fn token_error_detail(status: StatusCode, text: &str, data: Option<&Value>) -> String {
    data.and_then(|data| {
        [&data["error_description"], &data["error"]]
            .into_iter()
            .find(|value| truthy(value))
            .map(error_text)
    })
    .or_else(|| (data.is_none() && !text.is_empty()).then(|| text.to_owned()))
    .unwrap_or_else(|| status.as_u16().to_string())
}
