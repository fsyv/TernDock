use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use digest_auth::{AuthContext, HttpMethod, WwwAuthenticateHeader};
use quick_xml::{Reader, events::Event};
use reqwest::{Body, Client, Method, Request, RequestBuilder, Response, StatusCode, header};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use url::{Position, Url};

use super::DEFAULT_FILE;
use crate::app_lock::AppLock;
use crate::http_network_proxy::{ClientProfile, NetworkProxy};

const RESOURCE_ID: &str = "/netcatty-vault.json";

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Config {
    endpoint: String,
    auth_type: String,
    username: String,
    password: String,
    token: String,
    allow_insecure: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Operation {
    Initialize,
    Upload,
    Download,
    Delete,
}

impl Operation {
    fn name(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Upload => "upload",
            Self::Download => "download",
            Self::Delete => "delete",
        }
    }
}

type WriteLock = tokio::sync::Mutex<()>;

fn write_lock(url: &Url) -> Arc<WriteLock> {
    static LOCKS: OnceLock<Mutex<HashMap<String, Weak<WriteLock>>>> = OnceLock::new();
    let mut locks = LOCKS
        .get_or_init(Mutex::default)
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    locks.retain(|_, lock| lock.strong_count() > 0);
    let entry = locks.entry(url.to_string()).or_default();
    if let Some(lock) = entry.upgrade() {
        return lock;
    }
    let lock = Arc::new(WriteLock::default());
    *entry = Arc::downgrade(&lock);
    lock
}

fn transport_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

fn endpoint(value: &str) -> Result<Url, String> {
    let value = value.trim();
    let url = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("https://{value}"))
    };
    let mut url = url.map_err(|_| "Invalid WebDAV endpoint")?;
    if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
        return Err("Invalid WebDAV endpoint".into());
    }
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_fragment(None);
    Ok(url)
}

fn vault_url(base: &Url, filename: &str) -> Url {
    let mut url = base.clone();
    url.path_segments_mut()
        .expect("validated HTTP URL")
        .pop_if_empty()
        .push(filename);
    url
}

struct Dav<'a> {
    client: Client,
    config: &'a Config,
    digest: Option<WwwAuthenticateHeader>,
}

impl Dav<'_> {
    fn digest_header(&mut self, request: &mut Request) -> Result<(), String> {
        if let Some(prompt) = &mut self.digest {
            let context = AuthContext::new_with_method(
                self.config.username.as_str(),
                self.config.password.as_str(),
                &request.url()[Position::BeforePath..Position::AfterQuery],
                request.body().and_then(Body::as_bytes),
                HttpMethod::from(request.method().as_str()),
            );
            let answer = prompt
                .respond(&context)
                .map_err(|error| error.to_string())?;
            let mut value = header::HeaderValue::from_str(&answer.to_string())
                .map_err(|_| "Invalid WebDAV Digest authorization header")?;
            value.set_sensitive(true);
            request.headers_mut().insert(header::AUTHORIZATION, value);
        }
        Ok(())
    }

    async fn send(&mut self, request: RequestBuilder) -> Result<Response, String> {
        let request = match self.config.auth_type.as_str() {
            "token" => request.bearer_auth(&self.config.token),
            "digest" => request,
            _ => request.basic_auth(&self.config.username, Some(&self.config.password)),
        };
        let mut request = request.build().map_err(transport_error)?;
        if self.config.auth_type != "digest" {
            return self.client.execute(request).await.map_err(transport_error);
        }
        self.digest_header(&mut request)?;
        let first_request = request
            .try_clone()
            .ok_or("WebDAV request cannot be retried")?;
        let response = self
            .client
            .execute(first_request)
            .await
            .map_err(transport_error)?;
        if response.status() != StatusCode::UNAUTHORIZED
            || response.url().origin() != request.url().origin()
        {
            return Ok(response);
        }
        let challenge = response
            .headers()
            .get_all(header::WWW_AUTHENTICATE)
            .iter()
            .filter_map(|header| header.to_str().ok())
            .find_map(|value| {
                let (scheme, fields) = value.split_once(' ')?;
                scheme.eq_ignore_ascii_case("digest").then_some(fields)
            });
        let Some(challenge) = challenge else {
            return Ok(response);
        };
        self.digest = Some(
            digest_auth::parse(&format!("Digest {challenge}"))
                .map_err(|error| error.to_string())?,
        );
        self.digest_header(&mut request)?;
        self.client.execute(request).await.map_err(transport_error)
    }

    async fn exists(&mut self, url: &Url) -> Result<bool, String> {
        let request = self
            .client
            .request(
                Method::from_bytes(b"PROPFIND").expect("static DAV method"),
                url.clone(),
            )
            .header(header::ACCEPT, "text/plain,application/xml")
            .header("Depth", "0");
        let response = self.send(request).await?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        checked(&response)?;
        stat_exists(&text(response).await?)
    }

    async fn get(&mut self, url: &Url, etag: Option<&str>) -> Result<Response, String> {
        let mut request = self
            .client
            .get(url.clone())
            .header(header::ACCEPT, "text/plain");
        if let Some(etag) = etag {
            request = request.header(header::IF_NONE_MATCH, etag);
        }
        self.send(request).await
    }

    async fn put(&mut self, url: &Url, body: &[u8], min_len: usize) -> Result<(), String> {
        let mut payload = body.to_vec();
        payload.resize(min_len.max(body.len()), b' ');
        let request = self
            .client
            .put(url.clone())
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(payload);
        checked(&self.send(request).await?)
    }

    async fn move_file(&mut self, from: &Url, to: &Url) -> Result<(), String> {
        let request = self
            .client
            .request(
                Method::from_bytes(b"MOVE").expect("static DAV method"),
                from.clone(),
            )
            .header("Destination", to.as_str())
            .header("Overwrite", "T");
        checked(&self.send(request).await?)
    }

    async fn delete(&mut self, url: &Url) -> Result<(), String> {
        if self.exists(url).await? {
            let response = self.send(self.client.delete(url.clone())).await?;
            if response.status() != StatusCode::NOT_FOUND {
                checked(&response)?;
            }
        }
        Ok(())
    }

    async fn read(&mut self, url: &Url) -> Result<(String, Option<String>), String> {
        let response = self.get(url, None).await?;
        checked(&response)?;
        let etag = response_etag(&response);
        Ok((text(response).await?, etag))
    }

    async fn existing_len(&mut self, url: &Url) -> Result<usize, String> {
        let exists = self.exists(url).await.map_err(|error| {
            format!("WebDAV replace aborted: could not check existing file ({error})")
        })?;
        if !exists {
            return Ok(0);
        }
        let (body, _) = self.read(url).await.map_err(|error| {
            format!("WebDAV replace aborted: could not read existing file length ({error})")
        })?;
        Ok(body.len())
    }

    async fn upload_atomic(
        &mut self,
        url: &Url,
        tmp: &Url,
        body: &[u8],
    ) -> Result<Option<String>, String> {
        let min_len = self.existing_len(tmp).await.unwrap_or_default();
        self.put(tmp, body, min_len).await?;
        self.move_file(tmp, url).await?;
        let (remote, etag) = self.read(url).await?;
        if matches_body(&remote, body) {
            return Ok(etag);
        }
        Err("WebDAV MOVE content verification failed".into())
    }

    async fn upload(
        &mut self,
        url: &Url,
        tmp: &Url,
        body: &[u8],
    ) -> Result<Option<String>, String> {
        if let Ok(etag) = self.upload_atomic(url, tmp, body).await {
            return Ok(etag);
        }
        // A server may forbid MOVE or retain the end of a longer file on an in-place PUT.
        // Keep the vault at its canonical path and verify the full content before returning.
        let _ = self.delete(tmp).await;
        let mut min_len = self.existing_len(url).await?;
        for _ in 0..3 {
            self.put(url, body, min_len).await?;
            let (remote, etag) = self.read(url).await.map_err(|error| {
                format!("WebDAV upload verification failed: could not re-read file ({error})")
            })?;
            if matches_body(&remote, body) {
                return Ok(etag);
            }
            min_len = min_len.max(remote.len());
        }
        Err("WebDAV upload verification failed: remote file still does not match uploaded body after padded PUT".into())
    }
}

fn matching_status(status: StatusCode) -> String {
    format!(
        "Invalid response: {} {}",
        status.as_u16(),
        status.canonical_reason().unwrap_or("")
    )
    .trim_end()
    .into()
}

fn checked(response: &Response) -> Result<(), String> {
    let status = response.status();
    if status.is_client_error() || status.is_server_error() {
        return Err(matching_status(status));
    }
    Ok(())
}

fn response_etag(response: &Response) -> Option<String> {
    response
        .headers()
        .get(header::ETAG)
        .and_then(|etag| etag.to_str().ok())
        .filter(|etag| !etag.is_empty())
        .map(str::to_owned)
}

async fn text(response: Response) -> Result<String, String> {
    let bytes = response.bytes().await.map_err(transport_error)?;
    Ok(String::from_utf8_lossy(bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&bytes)).into_owned())
}

fn stat_exists(xml: &str) -> Result<bool, String> {
    let mut reader = Reader::from_str(xml);
    let mut depth = 0;
    let mut multistatus = false;
    let mut in_response = false;
    let mut in_propstat = false;
    loop {
        match reader.read_event().map_err(|error| error.to_string())? {
            Event::Start(tag) => {
                depth += 1;
                match (depth, tag.local_name().as_ref()) {
                    (1, "multistatus") => multistatus = true,
                    (2, "response") if multistatus => in_response = true,
                    (3, "propstat") if in_response => in_propstat = true,
                    (4, "status") if in_propstat => {
                        let line = reader
                            .read_text(tag.name())
                            .map_err(|error| error.to_string())?;
                        let code = line
                            .split_whitespace()
                            .nth(1)
                            .and_then(|token| StatusCode::from_bytes(token.as_bytes()).ok())
                            .ok_or("Failed getting item stat: bad response")?;
                        return match code {
                            StatusCode::NOT_FOUND => Ok(false),
                            code if code.is_client_error() || code.is_server_error() => {
                                Err(matching_status(code))
                            }
                            _ => Ok(true),
                        };
                    }
                    _ => {}
                }
            }
            Event::End(_) => {
                if depth == 2 {
                    in_response = false;
                }
                if depth == 3 {
                    in_propstat = false;
                }
                depth -= 1;
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Err(if multistatus {
        "Failed getting item stat: bad response"
    } else {
        "Invalid response: No root multistatus found"
    }
    .into())
}

fn matches_body(remote: &str, body: &[u8]) -> bool {
    remote
        .as_bytes()
        .strip_prefix(body)
        .is_some_and(|tail| std::str::from_utf8(tail).is_ok_and(|tail| tail.trim().is_empty()))
}

fn parse_vault(text: &str) -> Result<Value, String> {
    if text.is_empty() {
        return Ok(Value::Null);
    }
    // Old servers sometimes kept the end of the preceding document after a shorter PUT.
    // Parse the complete first JSON value without accepting a truncated or malformed value.
    serde_json::Deserializer::from_str(text)
        .into_iter::<Value>()
        .next()
        .ok_or("Unexpected end of JSON input")?
        .map_err(|error| error.to_string())
}

fn with_etag(mut value: Value, etag: Option<String>) -> Value {
    if let Some(etag) = etag {
        value["etag"] = Value::String(etag);
    }
    value
}

async fn run(
    proxy: &NetworkProxy,
    operation: Operation,
    config: Option<Config>,
    synced_file: Option<Value>,
    etag: Option<&str>,
) -> Result<Value, String> {
    let config = config.ok_or("Missing WebDAV config")?;
    let endpoint = endpoint(&config.endpoint)?;
    let url = vault_url(&endpoint, DEFAULT_FILE);
    let mut dav = Dav {
        client: proxy
            .client_for(
                ClientProfile::Web {
                    allow_insecure: config.allow_insecure,
                },
                &endpoint,
            )
            .await?,
        config: &config,
        digest: None,
    };
    match operation {
        Operation::Initialize => {
            dav.exists(&url).await?;
            Ok(json!({ "resourceId": RESOURCE_ID }))
        }
        Operation::Upload => {
            let body = serde_json::to_vec(&synced_file.ok_or("Missing syncedFile")?)
                .map_err(|error| error.to_string())?;
            let tmp = vault_url(&endpoint, &format!("{DEFAULT_FILE}.tmp"));
            let lock = write_lock(&url);
            let _guard = lock.lock().await;
            let etag = dav.upload(&url, &tmp, &body).await?;
            Ok(with_etag(json!({ "resourceId": RESOURCE_ID }), etag))
        }
        Operation::Download => {
            let etag = etag.filter(|etag| !etag.is_empty());
            let response = dav.get(&url, etag).await?;
            match response.status() {
                StatusCode::NOT_FOUND => Ok(json!({ "syncedFile": null })),
                StatusCode::NOT_MODIFIED if etag.is_some() => {
                    Ok(json!({ "syncedFile": null, "notModified": true }))
                }
                _ => {
                    checked(&response)?;
                    let etag = response_etag(&response);
                    let file = parse_vault(&text(response).await?)?;
                    Ok(with_etag(json!({ "syncedFile": file }), etag))
                }
            }
        }
        Operation::Delete => {
            let lock = write_lock(&url);
            let _guard = lock.lock().await;
            dav.delete(&url).await?;
            Ok(json!({ "ok": true }))
        }
    }
}

#[tauri::command]
pub async fn webdav_sync(
    window: WebviewWindow,
    operation: Operation,
    config: Option<Config>,
    synced_file: Option<Value>,
    etag: Option<String>,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    run(
        &window.state::<NetworkProxy>(),
        operation,
        config,
        synced_file,
        etag.as_deref(),
    )
    .await
    .map_err(|error| format!("WebDAV {} failed: {error}", operation.name()))
}
