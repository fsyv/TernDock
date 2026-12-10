use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Client, StatusCode, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{Manager, WebviewWindow};

use super::{
    DEFAULT_FILE, TextResponse, encode_component, excerpt, expires_at, file_content, nonempty,
    provider_client, required, send, token_error_detail, token_form, truthy,
};
use crate::app_lock::AppLock;

const TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const GRAPH: &str = "https://graph.microsoft.com/v1.0/me";
const MICROSOFT_SERVICES: &str = "Microsoft services";
const DEFAULT_SCOPE: &str = "https://graph.microsoft.com/Files.ReadWrite.AppFolder https://graph.microsoft.com/User.Read offline_access";

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Exchange,
    Refresh,
    UserInfo,
    Find,
    Upload,
    Download,
    Delete,
}

async fn tokens(client: &Client, operation: Operation, payload: &Value) -> Result<Value, String> {
    let client_id = required(payload, "clientId", "Missing OneDrive clientId")?;
    let mut fields = vec![("client_id", client_id)];
    let (refresh, label) = if matches!(operation, Operation::Exchange) {
        fields.extend([
            (
                "code",
                required(payload, "code", "Missing authorization code")?,
            ),
            (
                "code_verifier",
                required(payload, "codeVerifier", "Missing codeVerifier")?,
            ),
            ("grant_type", "authorization_code"),
            (
                "redirect_uri",
                required(payload, "redirectUri", "Missing redirectUri")?,
            ),
        ]);
        (None, "OneDrive token exchange")
    } else {
        let token = required(payload, "refreshToken", "Missing refreshToken")?;
        fields.extend([("refresh_token", token), ("grant_type", "refresh_token")]);
        (Some(token), "OneDrive token refresh")
    };
    fields.push((
        "scope",
        nonempty(&payload["scope"]).unwrap_or(DEFAULT_SCOPE),
    ));
    let data = token_form(
        client,
        TOKEN_URL,
        &fields,
        label,
        MICROSOFT_SERVICES,
        |status, text, data| {
            let detail = token_error_detail(status, text, data);
            let code = match data {
                Some(data) => data["error"].as_str(),
                None => Some(text),
            };
            if refresh.is_some()
                && matches!(
                    code,
                    Some("invalid_grant" | "interaction_required" | "consent_required" | "login_required")
                )
            {
                format!("ONEDRIVE_REAUTH_REQUIRED: OneDrive session expired, please reconnect. ({detail})")
            } else {
                format!("{label} failed: {detail}")
            }
        },
    )
    .await?;
    let mut result = Map::from_iter([("expiresAt".into(), expires_at(&data["expires_in"]))]);
    for (source, target) in [
        ("access_token", "accessToken"),
        ("token_type", "tokenType"),
        ("scope", "scope"),
    ] {
        if let Some(value) = data.get(source) {
            result.insert(target.into(), value.clone());
        }
    }
    let returned_refresh = data.get("refresh_token");
    let refresh = match refresh {
        Some(prior) => returned_refresh
            .filter(|value| truthy(value))
            .cloned()
            .or_else(|| Some(Value::from(prior))),
        None => returned_refresh.cloned(),
    };
    if let Some(refresh) = refresh {
        result.insert("refreshToken".into(), refresh);
    }
    Ok(Value::Object(result))
}

fn parse_json(text: &str, label: &str) -> Result<Value, String> {
    serde_json::from_str::<Value>(text)
        .ok()
        .filter(truthy)
        .ok_or_else(|| format!("{label} invalid JSON: {}", excerpt(text, 200)))
}

fn check_status(status: StatusCode, text: &str, label: &str) -> Result<(), String> {
    if status.is_success() {
        return Ok(());
    }
    Err(format!(
        "{label} failed: {} - {}",
        status.as_u16(),
        excerpt(text, 200)
    ))
}

async fn avatar(client: &Client, token: &str) -> Option<String> {
    let response = client
        .get(format!("{GRAPH}/photo/$value"))
        .bearer_auth(token)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    let content_type = response
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.is_empty())
        .unwrap_or("image/jpeg")
        .to_owned();
    let bytes = response.bytes().await.ok()?;
    Some(format!(
        "data:{content_type};base64,{}",
        STANDARD.encode(bytes)
    ))
}

async fn user_info(client: &Client, token: &str) -> Result<Value, String> {
    let label = "OneDrive userinfo";
    let request = client.get(GRAPH).bearer_auth(token);
    let TextResponse { status, text } = send(request, label, MICROSOFT_SERVICES).await?;
    check_status(status, &text, label)?;
    let user = parse_json(&text, label)?;
    let mut result = Map::new();
    for (source, target) in [("id", "id"), ("displayName", "name")] {
        if let Some(value) = user.get(source) {
            result.insert(target.into(), value.clone());
        }
    }
    if let Some(email) = user
        .get("mail")
        .filter(|value| truthy(value))
        .or_else(|| user.get("userPrincipalName"))
    {
        result.insert("email".into(), email.clone());
    }
    if let Some(photo) = avatar(client, token).await {
        result.insert("avatarDataUrl".into(), Value::from(photo));
    }
    Ok(Value::Object(result))
}

async fn execute(client: &Client, operation: Operation, payload: &Value) -> Result<Value, String> {
    if matches!(operation, Operation::Exchange | Operation::Refresh) {
        return tokens(client, operation, payload).await;
    }
    let token = required(payload, "accessToken", "Missing accessToken")?;
    let filename = nonempty(&payload["fileName"]).unwrap_or(DEFAULT_FILE);
    let app_file = format!(
        "{GRAPH}/drive/special/approot:/{}",
        encode_component(filename)
    );
    match operation {
        Operation::UserInfo => user_info(client, token).await,
        Operation::Find => {
            let label = "OneDrive find sync file";
            let request = client.get(app_file).bearer_auth(token);
            let TextResponse { status, text } = send(request, label, MICROSOFT_SERVICES).await?;
            if status == StatusCode::NOT_FOUND {
                return Ok(json!({ "fileId": null }));
            }
            check_status(status, &text, label)?;
            let item: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
            Ok(json!({ "fileId": item.get("id").filter(|id| truthy(id)) }))
        }
        Operation::Upload => {
            let label = "OneDrive upload";
            let request = client
                .put(format!("{app_file}:/content"))
                .bearer_auth(token)
                .header(header::CONTENT_TYPE, "application/json")
                .body(file_content(payload)?);
            let TextResponse { status, text } = send(request, label, MICROSOFT_SERVICES).await?;
            check_status(status, &text, label)?;
            let item = serde_json::from_str::<Value>(&text).ok();
            let id = item
                .as_ref()
                .and_then(|item| item.get("id"))
                .filter(|id| truthy(id));
            Ok(json!({ "fileId": id }))
        }
        Operation::Download => {
            let item_url = match payload["fileId"].as_str().filter(|id| !id.is_empty()) {
                Some(id) => format!("{GRAPH}/drive/items/{}", encode_component(id)),
                None => app_file,
            };
            let label = "OneDrive download item";
            let request = client.get(item_url).bearer_auth(token);
            let TextResponse { status, text } = send(request, label, MICROSOFT_SERVICES).await?;
            if status == StatusCode::NOT_FOUND {
                return Ok(json!({ "syncedFile": null }));
            }
            check_status(status, &text, label)?;
            let item = parse_json(&text, label)?;
            let url = nonempty(&item["@microsoft.graph.downloadUrl"])
                .ok_or("OneDrive download item missing @microsoft.graph.downloadUrl")?;
            // Graph returns a preauthenticated URL on the file host.
            let TextResponse { status, text } = send(
                client.get(url),
                "OneDrive download content",
                MICROSOFT_SERVICES,
            )
            .await?;
            check_status(status, &text, "OneDrive download content")?;
            let synced_file = parse_json(&text, "OneDrive download")?;
            Ok(json!({ "syncedFile": synced_file }))
        }
        Operation::Delete => {
            let id = required(payload, "fileId", "Missing fileId")?;
            let label = "OneDrive delete";
            let request = client
                .delete(format!("{GRAPH}/drive/items/{}", encode_component(id)))
                .bearer_auth(token);
            let TextResponse { status, text } = send(request, label, MICROSOFT_SERVICES).await?;
            if status != StatusCode::NOT_FOUND {
                check_status(status, &text, label)?;
            }
            Ok(json!({ "ok": true }))
        }
        Operation::Exchange | Operation::Refresh => unreachable!("OAuth handled before Graph"),
    }
}

#[tauri::command]
pub async fn onedrive(
    window: WebviewWindow,
    operation: Operation,
    payload: Value,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    execute(&provider_client(&window)?, operation, &payload).await
}
