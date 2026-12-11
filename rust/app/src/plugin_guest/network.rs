use std::{
    collections::HashMap,
    sync::Mutex,
    time::{Duration, Instant},
};

use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{
    Method, Url,
    header::{self, HeaderMap, HeaderName, HeaderValue},
};
use serde_json::{Map, Value, json};
use tauri::{AppHandle, Manager};

use super::{InstalledPlugin, Plugins, field};
use crate::http_network_proxy::{ClientProfile, NetworkProxy};

const BODY_MAX: usize = 128 * 1024;
const HEADER_MAX: usize = 64 * 1024;
const RATE_MAX: usize = 128 * 1024 * 1024;
const REDIRECTS: usize = 5;

#[derive(Default)]
pub(super) struct Network(Mutex<HashMap<String, (Instant, usize)>>);

impl Network {
    pub(super) fn clear(&self, plugin: Option<&str>) {
        self.0
            .lock()
            .unwrap()
            .retain(|key, _| plugin.is_some_and(|id| id != key));
    }

    fn charge(&self, id: &str, size: usize) -> Result<(), String> {
        let mut quota = self.0.lock().unwrap();
        let now = Instant::now();
        let counter = quota.entry(id.into()).or_insert((now, 0));
        if now.duration_since(counter.0) >= Duration::from_secs(60) {
            *counter = (now, 0);
        }
        if counter.1 + size > RATE_MAX {
            return Err("Plugin network request exceeded its quota".into());
        }
        counter.1 += size;
        Ok(())
    }
}

impl Plugins {
    pub(super) async fn network_request(
        &self,
        app: &AppHandle,
        plugin: &InstalledPlugin,
        runtime: &str,
        request: &Value,
    ) -> Result<Value, String> {
        let text = field(request, "url")?;
        if text.encode_utf16().count() > 8192 {
            return Err("Plugin network URL is invalid".into());
        }
        let mut url = Url::parse(text).map_err(|_| "Plugin network URL is invalid")?;
        let mut origin = network_origin(&url)?;
        let mut method = match request["method"].as_str().unwrap_or("GET") {
            "GET" => Method::GET,
            "POST" => Method::POST,
            "PUT" => Method::PUT,
            "PATCH" => Method::PATCH,
            "DELETE" => Method::DELETE,
            "HEAD" => Method::HEAD,
            _ => return Err("Plugin network method is unsupported".into()),
        };
        let mut body = request.get("body").map(decode_body).transpose()?;
        if body.is_some() && matches!(method, Method::GET | Method::HEAD) {
            return Err("Plugin network GET and HEAD requests cannot contain a body".into());
        }
        let mut headers = request
            .get("headers")
            .map(request_headers)
            .transpose()?
            .unwrap_or_default();
        let deadline = if request["timeoutMs"].is_null() {
            30_000
        } else {
            request["timeoutMs"]
                .as_u64()
                .filter(|value| (1..=300_000).contains(value))
                .ok_or("Plugin network timeout is invalid")?
        };
        let revision = self.permissions.revision(plugin);
        self.authorize_resource(
            app,
            "main",
            plugin,
            ("network", &origin),
            &format!("Connect to {origin}"),
            None,
        )
        .await?;
        if let Some(lease) = request.get("credentialLease") {
            super::extensions::validate("SecretLeaseRef", lease)?;
            let authorization = request.get("authorization");
            if let Some(authorization) = authorization {
                super::extensions::validate("PluginNetworkAuthorization", authorization)?;
            }
            let text =
                self.consume_lease(app, plugin, runtime, &format!("network:{origin}"), lease)?;
            let value = if authorization.is_some_and(|value| value["scheme"] == "Basic") {
                let username = authorization
                    .and_then(|value| value["username"].as_str())
                    .unwrap_or_default();
                format!("Basic {}", STANDARD.encode(format!("{username}:{text}")))
            } else {
                format!("Bearer {text}")
            };
            let mut header = HeaderValue::from_str(&value)
                .map_err(|_| "Plugin network credential is invalid")?;
            header.set_sensitive(true);
            headers.insert(header::AUTHORIZATION, header);
        }
        let result = async {
            for redirects in 0..=REDIRECTS {
                let client = app
                    .state::<NetworkProxy>()
                    .client_for(ClientProfile::Ai { allow_insecure: false }, &url)
                    .await?;
                self.assert_extension(app, plugin, &revision)?;
                if app.get_webview_window(runtime).is_none() {
                    return Err("Plugin network runtime is closed".into());
                }
                let mut outgoing = client
                    .request(method.clone(), url.clone())
                    .headers(headers.clone());
                if let Some(bytes) = &body {
                    self.network.charge(&plugin.id, bytes.len())?;
                    outgoing = outgoing.body(bytes.clone());
                }
                let mut response = outgoing
                    .send()
                    .await
                    .map_err(|error| error.without_url().to_string())?;
                if network_origin(response.url())? != origin {
                    return Err("Plugin transport followed an unauthorized redirect".into());
                }
                let status = response.status();
                let visible_headers = response_headers(response.headers())?;
                if status.is_redirection()
                    && let Some(location) = visible_headers.get("location").and_then(Value::as_str)
                {
                    if redirects == REDIRECTS {
                        return Err("Plugin network redirect limit exceeded".into());
                    }
                    let next = url
                        .join(location)
                        .map_err(|_| "Plugin network redirect URL is invalid")?;
                    let next_origin = network_origin(&next)?;
                    self.authorize_resource(
                        app,
                        "main",
                        plugin,
                        ("network", &next_origin),
                        &format!("Follow network redirect to {next_origin}"),
                        None,
                    )
                    .await?;
                    if origin != next_origin {
                        headers.remove(header::AUTHORIZATION);
                    }
                    if status.as_u16() == 303
                        || (matches!(status.as_u16(), 301 | 302) && method == Method::POST)
                    {
                        if method != Method::HEAD {
                            method = Method::GET;
                        }
                        body = None;
                        for key in [
                            header::CONTENT_ENCODING,
                            header::CONTENT_LANGUAGE,
                            header::CONTENT_TYPE,
                        ] {
                            headers.remove(key);
                        }
                    }
                    url = next;
                    origin = next_origin;
                    continue;
                }
                if response
                    .content_length()
                    .is_some_and(|bytes| bytes > BODY_MAX as u64)
                {
                    return Err("Plugin network response is too large".into());
                }
                let mut bytes = Vec::new();
                while let Some(chunk) = response
                    .chunk()
                    .await
                    .map_err(|error| error.without_url().to_string())?
                {
                    if chunk.len() + bytes.len() > BODY_MAX {
                        return Err("Plugin network response is too large".into());
                    }
                    bytes.extend(chunk);
                }
                self.network.charge(&plugin.id, bytes.len())?;
                self.assert_extension(app, plugin, &revision)?;
                return Ok(
                    json!({"url": response.url().as_str(), "status": status.as_u16(), "headers": visible_headers,
                    "body": {"encoding": "base64", "data": STANDARD.encode(bytes)}}),
                );
            }
            Err("Plugin network redirect handling failed".into())
        };
        tokio::time::timeout(Duration::from_millis(deadline), result)
            .await
            .map_err(|_| "Plugin network request timed out")?
    }
}

fn network_origin(url: &Url) -> Result<String, String> {
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(
            "Plugin network access requires an HTTP or HTTPS URL without credentials".into(),
        );
    }
    let origin = url.origin().ascii_serialization();
    if origin.len() > 2048 {
        return Err("Plugin network origin is invalid".into());
    }
    Ok(origin)
}

fn decode_body(body: &Value) -> Result<Vec<u8>, String> {
    let text = body["data"]
        .as_str()
        .ok_or("Plugin network request body is invalid")?;
    if text.len() > 4 * BODY_MAX.div_ceil(3) {
        return Err("Plugin network request body is too large".into());
    }
    let decoded = match body["encoding"].as_str() {
        Some("utf8") => text.as_bytes().to_vec(),
        Some("base64") => STANDARD
            .decode(text)
            .map_err(|_| "Plugin network base64 body is not canonical")?,
        _ => return Err("Plugin network request body encoding is unsupported".into()),
    };
    if decoded.len() > BODY_MAX {
        return Err("Plugin network request body is too large".into());
    }
    Ok(decoded)
}

fn request_headers(value: &Value) -> Result<HeaderMap, String> {
    let entries = value
        .as_object()
        .filter(|entries| entries.len() <= 64)
        .ok_or("Plugin network headers are invalid or too numerous")?;
    let mut headers = HeaderMap::new();
    let mut total = 0;
    for (name, value) in entries {
        let name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| "Plugin network header name is invalid")?;
        if matches!(
            name.as_str(),
            "connection"
                | "content-length"
                | "cookie"
                | "host"
                | "proxy-authorization"
                | "transfer-encoding"
        ) {
            return Err(format!(
                "Plugin network request header is forbidden: {name}"
            ));
        }
        let value = value
            .as_str()
            .filter(|text| text.encode_utf16().count() <= 8192)
            .ok_or("Plugin network header value is invalid")?;
        total += name.as_str().len() + value.len();
        if total > HEADER_MAX {
            return Err("Plugin network request headers are too large".into());
        }
        let mut value =
            HeaderValue::from_str(value).map_err(|_| "Plugin network header value is invalid")?;
        if name == header::AUTHORIZATION {
            value.set_sensitive(true);
        }
        headers.insert(name, value);
    }
    Ok(headers)
}

fn response_headers(headers: &HeaderMap) -> Result<Map<String, Value>, String> {
    let mut results = Map::new();
    let mut total = 0;
    for name in headers.keys().filter(|name| **name != header::SET_COOKIE) {
        let value = headers
            .get_all(name)
            .iter()
            .map(|value| String::from_utf8_lossy(value.as_bytes()))
            .collect::<Vec<_>>()
            .join(", ");
        total += name.as_str().len() + value.len();
        if total > HEADER_MAX || results.len() >= 64 {
            return Err("Plugin network response headers are too large".into());
        }
        results.insert(name.as_str().into(), json!(value));
    }
    Ok(results)
}
