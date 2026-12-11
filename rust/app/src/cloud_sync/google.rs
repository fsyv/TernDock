use reqwest::{Client, Method, RequestBuilder, StatusCode, header};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tauri::{Manager, WebviewWindow};
use uuid::Uuid;

use super::{
    DEFAULT_FILE, TextResponse, encode_component, error_text, excerpt, expires_at, file_content,
    nonempty, provider_client, required, send, token_error_detail, token_form, truthy,
};
use crate::app_lock::AppLock;

const GOOGLE_SERVICES: &str = "Google services";

#[derive(Clone, Copy)]
struct Endpoints<'a> {
    token: &'a str,
    user_info: &'a str,
    drive: &'a str,
    upload: &'a str,
}

const GOOGLE: Endpoints<'static> = Endpoints {
    token: "https://oauth2.googleapis.com/token",
    user_info: "https://www.googleapis.com/oauth2/v2/userinfo",
    drive: "https://www.googleapis.com/drive/v3",
    upload: "https://www.googleapis.com/upload/drive/v3",
};

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Exchange,
    Refresh,
    UserInfo,
    Find,
    Create,
    Update,
    Download,
    Delete,
}

impl Operation {
    fn drive_label(self) -> &'static str {
        match self {
            Self::Find => "Google Drive",
            Self::Create => "Google Drive upload",
            Self::Update => "Google Drive update",
            Self::Download => "Google Drive download",
            Self::Delete => "Google Drive delete",
            _ => unreachable!("token and user information operations are handled separately"),
        }
    }
}

async fn tokens(
    client: &Client,
    endpoints: Endpoints<'_>,
    operation: Operation,
    payload: &Value,
) -> Result<Value, String> {
    let client_id = required(payload, "clientId", "Missing Google clientId")?;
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
        (None, "Google token exchange")
    } else {
        let token = required(payload, "refreshToken", "Missing refreshToken")?;
        fields.extend([("refresh_token", token), ("grant_type", "refresh_token")]);
        (Some(token), "Google token refresh")
    };
    if let Some(secret) = nonempty(&payload["clientSecret"]) {
        fields.push(("client_secret", secret));
    }
    let data = token_form(
        client,
        endpoints.token,
        &fields,
        label,
        GOOGLE_SERVICES,
        |status, text, data| format!("{label} failed: {}", token_error_detail(status, text, data)),
    )
    .await?;
    let mut result = Map::new();
    if let Some(token) = data.get("access_token") {
        result.insert("accessToken".into(), token.clone());
    }
    if let Some(refresh) = refresh
        .map(Value::from)
        .or_else(|| data.get("refresh_token").cloned())
    {
        result.insert("refreshToken".into(), refresh);
    }
    result.insert("expiresAt".into(), expires_at(&data["expires_in"]));
    for (source, target) in [("token_type", "tokenType"), ("scope", "scope")] {
        if let Some(value) = data.get(source) {
            result.insert(target.into(), value.clone());
        }
    }
    Ok(Value::Object(result))
}

async fn user_info(client: &Client, endpoint: &str, token: &str) -> Result<Value, String> {
    let TextResponse { status, text } = send(
        client.get(endpoint).bearer_auth(token),
        "Google userinfo",
        GOOGLE_SERVICES,
    )
    .await?;
    if !status.is_success() {
        return Err(format!(
            "Google userinfo failed: {} - {}",
            status.as_u16(),
            excerpt(&text, 200)
        ));
    }
    serde_json::from_str(&text)
        .map_err(|_| format!("Google userinfo invalid JSON: {}", excerpt(&text, 200)))
}

fn query_url(base: &str, params: &[(&str, &str)]) -> String {
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    query.extend_pairs(params.iter().copied());
    format!("{base}?{}", query.finish())
}

fn drive_request(
    client: &Client,
    endpoints: Endpoints<'_>,
    operation: Operation,
    payload: &Value,
    token: &str,
) -> Result<RequestBuilder, String> {
    let files = format!("{}/files", endpoints.drive);
    let uploads = format!("{}/files", endpoints.upload);
    let request = match operation {
        Operation::Find => {
            let name = nonempty(&payload["fileName"]).unwrap_or(DEFAULT_FILE);
            let name = name.replace('\\', "\\\\").replace('\'', "\\'");
            let search = format!("name = '{name}'");
            client.get(query_url(
                &files,
                &[
                    ("spaces", "appDataFolder"),
                    ("q", &search),
                    ("fields", "files(id, name, modifiedTime)"),
                ],
            ))
        }
        Operation::Create => {
            let name = nonempty(&payload["fileName"]).unwrap_or(DEFAULT_FILE);
            let content = file_content(payload)?;
            let boundary = format!("----netcatty_{}", Uuid::new_v4());
            let metadata = json!({ "name": name, "parents": ["appDataFolder"] });
            let part =
                format!("--{boundary}\r\nContent-Type: application/json; charset=UTF-8\r\n\r\n");
            let body = format!("{part}{metadata}\r\n{part}{content}\r\n--{boundary}--\r\n");
            client
                .post(format!("{uploads}?uploadType=multipart"))
                .header(
                    header::CONTENT_TYPE,
                    format!("multipart/related; boundary={boundary}"),
                )
                .body(body)
        }
        Operation::Update | Operation::Download | Operation::Delete => {
            let id = required(payload, "fileId", "Missing fileId")?;
            let id = encode_component(id);
            match operation {
                Operation::Update => client
                    .request(Method::PATCH, format!("{uploads}/{id}?uploadType=media"))
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(file_content(payload)?),
                Operation::Download => client.get(format!("{files}/{id}?alt=media")),
                Operation::Delete => client.delete(format!("{files}/{id}")),
                _ => unreachable!(),
            }
        }
        _ => unreachable!("token and user information operations are handled separately"),
    };
    Ok(request
        .header(header::ACCEPT, "application/json")
        .bearer_auth(token))
}

fn api_error(status: StatusCode, text: &str) -> String {
    let data = serde_json::from_str::<Value>(text).unwrap_or(Value::Null);
    let message = [
        &data["error"]["message"],
        &data["error_description"],
        &data["error"],
    ]
    .into_iter()
    .find(|value| truthy(value))
    .map(error_text)
    .unwrap_or_else(|| {
        if text.trim().is_empty() {
            "Unknown error".into()
        } else {
            text.trim().into()
        }
    });
    format!("{} - {}", status.as_u16(), excerpt(&message, 300))
}

fn drive_result(
    operation: Operation,
    TextResponse { status, text }: TextResponse,
) -> Result<Value, String> {
    if !status.is_success() {
        match (operation, status) {
            (Operation::Download, StatusCode::NOT_FOUND) => {
                return Ok(json!({ "syncedFile": null }));
            }
            (Operation::Delete, StatusCode::NOT_FOUND) => return Ok(json!({ "ok": true })),
            (_, StatusCode::UNAUTHORIZED) => {
                return Err("Token expired or invalid. Please reconnect Google Drive.".into());
            }
            (Operation::Find | Operation::Create | Operation::Update, StatusCode::FORBIDDEN) => {
                return Err(
                    "Google Drive API not enabled. Please enable it in Google Cloud Console."
                        .into(),
                );
            }
            _ => {}
        }
        let suffix = if matches!(operation, Operation::Find) {
            " API error"
        } else {
            " error"
        };
        return Err(format!(
            "{}{suffix}: {}",
            operation.drive_label(),
            api_error(status, &text)
        ));
    }
    match operation {
        Operation::Update | Operation::Delete => Ok(json!({ "ok": true })),
        Operation::Find => {
            let data = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
            let id = data["files"]
                .get(0)
                .and_then(|file| file.get("id"))
                .filter(|value| truthy(value));
            Ok(json!({ "fileId": id }))
        }
        Operation::Create => {
            let data = serde_json::from_str::<Value>(&text).unwrap_or(Value::Null);
            let id = nonempty(&data["id"]).ok_or_else(|| {
                format!(
                    "Google Drive upload invalid response: {}",
                    excerpt(&text, 200)
                )
            })?;
            Ok(json!({ "fileId": id }))
        }
        Operation::Download => {
            let file = serde_json::from_str::<Value>(&text)
                .ok()
                .filter(truthy)
                .ok_or_else(|| {
                    format!(
                        "Google Drive download invalid JSON: {}",
                        excerpt(&text, 200)
                    )
                })?;
            Ok(json!({ "syncedFile": file }))
        }
        _ => unreachable!("token and user information operations are handled separately"),
    }
}

async fn execute(
    client: &Client,
    endpoints: Endpoints<'_>,
    operation: Operation,
    payload: &Value,
) -> Result<Value, String> {
    if matches!(operation, Operation::Exchange | Operation::Refresh) {
        return tokens(client, endpoints, operation, payload).await;
    }
    let token = required(payload, "accessToken", "Missing accessToken")?;
    if matches!(operation, Operation::UserInfo) {
        return user_info(client, endpoints.user_info, token).await;
    }
    let request = drive_request(client, endpoints, operation, payload, token)?;
    let response = send(request, operation.drive_label(), GOOGLE_SERVICES).await?;
    drive_result(operation, response)
}

#[tauri::command]
pub async fn google_drive(
    window: WebviewWindow,
    operation: Operation,
    payload: Value,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    execute(&provider_client(&window)?, GOOGLE, operation, &payload).await
}
