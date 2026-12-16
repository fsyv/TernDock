use std::collections::HashMap;
use std::future::Future;
use std::sync::Mutex;

use reqwest::{Client, Method, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{Manager, State, WebviewWindow};
use tokio::sync::oneshot;
use url::Url;
use uuid::Uuid;

use super::{TextResponse, excerpt, expires_at, provider_client, send, token_form, truthy};
use crate::app_lock::AppLock;

const DEVICE_URL: &str = "https://github.com/login/device/code";
const TOKEN_URL: &str = "https://github.com/login/oauth/access_token";
const DEVICE_GRANT: &str = "urn:ietf:params:oauth:grant-type:device_code";

#[derive(Default)]
pub struct Requests(Mutex<HashMap<String, PendingRequest>>);

struct PendingRequest {
    id: Uuid,
    cancel: oneshot::Sender<()>,
}

struct RequestRegistration<'a> {
    requests: &'a Requests,
    key: &'a str,
    id: Uuid,
}

impl Drop for RequestRegistration<'_> {
    fn drop(&mut self) {
        let mut polls = self
            .requests
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if polls.get(self.key).is_some_and(|poll| poll.id == self.id) {
            polls.remove(self.key);
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Start,
    Poll,
    Refresh,
    Cancel,
    DownloadRaw,
    Api,
}

fn text(value: &Value) -> Option<&str> {
    value.as_str().filter(|value| !value.is_empty())
}

fn client_id(payload: &Value) -> &str {
    text(&payload["clientId"]).unwrap_or(option_env!("VITE_SYNC_GITHUB_CLIENT_ID").unwrap_or(""))
}

async fn device_code(client: &Client, payload: &Value) -> Result<Value, String> {
    let label = "GitHub device flow";
    let scope = text(&payload["scope"]).unwrap_or("gist read:user");
    let data = token_form(
        client,
        DEVICE_URL,
        &[("client_id", client_id(payload)), ("scope", scope)],
        label,
        "",
        |status, body, _| format!("{label} failed: {} - {body}", status.as_u16()),
    )
    .await?;
    let interval = data.get("interval").filter(|value| truthy(value));
    let mut result = Map::from_iter([
        ("expiresAt".into(), expires_at(&data["expires_in"])),
        (
            "interval".into(),
            interval.cloned().unwrap_or(Value::from(5)),
        ),
    ]);
    for (source, target) in [
        ("device_code", "deviceCode"),
        ("user_code", "userCode"),
        ("verification_uri", "verificationUri"),
    ] {
        if let Some(value) = data.get(source) {
            result.insert(target.into(), value.clone());
        }
    }
    Ok(Value::Object(result))
}

async fn poll(client: &Client, requests: &Requests, payload: &Value) -> Result<Value, String> {
    let code = text(&payload["deviceCode"]).ok_or("Missing deviceCode")?;
    let label = "GitHub token polling";
    let fields = [
        ("client_id", client_id(payload)),
        ("device_code", code),
        ("grant_type", DEVICE_GRANT),
    ];
    let request = token_form(client, TOKEN_URL, &fields, label, "", |status, body, _| {
        format!("{label} failed: {} - {body}", status.as_u16())
    });
    cancellable(
        requests,
        text(&payload["pollId"]),
        "GitHub token polling aborted",
        request,
    )
    .await
}

async fn cancellable<T>(
    requests: &Requests,
    key: Option<&str>,
    aborted: &str,
    request: impl Future<Output = Result<T, String>>,
) -> Result<T, String> {
    let Some(key) = key else {
        return request.await;
    };
    let id = Uuid::new_v4();
    let (cancel, mut cancelled) = oneshot::channel();
    requests
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .insert(key.to_owned(), PendingRequest { id, cancel });
    let _registration = RequestRegistration { requests, key, id };
    tokio::select! {
        biased;
        _ = &mut cancelled => Err(aborted.into()),
        response = request => response,
    }
}

async fn api(client: &Client, requests: &Requests, payload: &Value) -> Result<Value, String> {
    let token = text(&payload["accessToken"]).ok_or("Missing GitHub access token")?;
    let url = text(&payload["url"])
        .and_then(|value| Url::parse(value).ok())
        .ok_or("Invalid GitHub API URL")?;
    if url.scheme() != "https"
        || url.host_str() != Some("api.github.com")
        || url.port().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err("GitHub API requests must use api.github.com".into());
    }
    let method = match (text(&payload["method"]), url.path()) {
        (Some("GET"), "/user" | "/gists") => Method::GET,
        (Some("POST"), "/gists") => Method::POST,
        (Some("GET"), path) if path.starts_with("/gists/") => Method::GET,
        (Some("PATCH"), path) if path.starts_with("/gists/") => Method::PATCH,
        (Some("DELETE"), path) if path.starts_with("/gists/") => Method::DELETE,
        _ => return Err("Unsupported GitHub sync API request".into()),
    };
    let mut request = client
        .request(method, url)
        .bearer_auth(token)
        .header(header::USER_AGENT, "Netcatty")
        .header(header::ACCEPT, "application/vnd.github.v3+json");
    if let Some(body) = payload["body"].as_str() {
        request = request
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.to_owned());
    }
    let TextResponse { status, text } = cancellable(
        requests,
        text(&payload["requestId"]),
        "GitHub API request aborted",
        send(request, "GitHub API", ""),
    )
    .await?;
    Ok(json!({
        "status": status.as_u16(),
        "statusText": status.canonical_reason().unwrap_or(""),
        "body": text,
    }))
}

fn raw_url(value: &Value) -> Result<Url, String> {
    let url = value
        .as_str()
        .and_then(|value| Url::parse(value).ok())
        .ok_or("Invalid GitHub Gist raw URL")?;
    if url.scheme() != "https"
        || url.host_str() != Some("gist.githubusercontent.com")
        || url.port().is_some()
    {
        return Err("GitHub Gist raw URL must use gist.githubusercontent.com".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("Invalid GitHub Gist raw URL".into());
    }
    Ok(url)
}

async fn download(client: &Client, payload: &Value) -> Result<Value, String> {
    let token = text(&payload["accessToken"]).ok_or("Missing GitHub access token")?;
    let request = client
        .get(raw_url(&payload["rawUrl"])?)
        .bearer_auth(token)
        .header(header::ACCEPT, "application/vnd.github.raw");
    let TextResponse { status, text } = send(request, "GitHub Gist", "").await?;
    if !status.is_success() {
        return Err(format!(
            "Failed to download full gist content: {} - {}",
            status.as_u16(),
            excerpt(&text, 200)
        ));
    }
    Ok(Value::String(text))
}

#[tauri::command]
pub async fn github_sync(
    window: WebviewWindow,
    requests: State<'_, Requests>,
    operation: Operation,
    payload: Value,
) -> Result<Value, String> {
    if matches!(operation, Operation::Cancel) {
        if let Some(key) = text(&payload) {
            let pending = requests
                .0
                .lock()
                .unwrap_or_else(|error| error.into_inner())
                .remove(key);
            if let Some(pending) = pending {
                let _ = pending.cancel.send(());
            }
        }
        return Ok(Value::Null);
    }
    window.state::<AppLock>().require_unlocked()?;
    let client = &provider_client(&window)?;
    match operation {
        Operation::Start => device_code(client, &payload).await,
        Operation::Poll => poll(client, &requests, &payload).await,
        Operation::Refresh => {
            let refresh = text(&payload["refreshToken"]).ok_or("Missing GitHub refresh token")?;
            let id = client_id(&payload);
            if id.is_empty() {
                return Err("Missing GitHub client ID".into());
            }
            token_form(
                client,
                TOKEN_URL,
                &[
                    ("client_id", id),
                    ("grant_type", "refresh_token"),
                    ("refresh_token", refresh),
                ],
                "GitHub token refresh",
                "GitHub",
                |status, _, _| format!("GitHub token refresh failed: {}", status.as_u16()),
            )
            .await
        }
        Operation::DownloadRaw => download(client, &payload).await,
        Operation::Api => api(client, &requests, &payload).await,
        Operation::Cancel => unreachable!("cancellation handled before starting a request"),
    }
}
