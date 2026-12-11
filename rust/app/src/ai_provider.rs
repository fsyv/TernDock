mod public_web;
mod stream;

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use reqwest::{Client, Method, Response, header};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{AppHandle, Manager, State, WebviewWindow};
use url::{Origin, Url};

use crate::app_lock::AppLock;
use crate::credentials;
use crate::http_network_proxy::{ClientProfile, NetworkProxy};

const MODEL_KEY: &str = "__IPC_SECURED__";
const SEARCH_KEY: &str = "__WEB_SEARCH_KEY__";
const FETCH_IDLE: Duration = Duration::from_secs(30);
const MAX_BODY: usize = 10 * 1024 * 1024;

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Provider {
    id: String,
    provider_id: String,
    api_key: Option<String>,
    #[serde(rename = "baseURL")]
    base_url: Option<String>,
    #[serde(default)]
    custom_headers: HashMap<String, String>,
    #[serde(default, rename = "skipTLSVerify")]
    skip_tls: bool,
}

impl Provider {
    fn origin(&self) -> Option<Origin> {
        let base = self.base_url.as_deref().filter(|base| !base.is_empty());
        let base = base.or(match self.provider_id.as_str() {
            "openai" => Some("https://api.openai.com"),
            "anthropic" => Some("https://api.anthropic.com"),
            "google" => Some("https://generativelanguage.googleapis.com"),
            "ollama" => Some("http://localhost:11434"),
            "openrouter" => Some("https://openrouter.ai"),
            _ => None,
        })?;
        parse_url(base).ok().map(|url| url.origin())
    }
}

#[derive(Clone)]
struct WebSearch {
    origin: Origin,
    key: Option<String>,
}

#[derive(Default)]
struct Config {
    providers: Vec<Provider>,
    web_search: Option<WebSearch>,
    temporary: HashMap<Origin, Instant>,
}

impl Config {
    fn allows(&self, url: &Url) -> bool {
        let host = url.host_str().unwrap_or("");
        let port = url.port_or_known_default().unwrap_or_default();
        if matches!(host, "localhost" | "127.0.0.1")
            && [11434, 1234, 3000, 3001, 5000, 5001, 8000, 8080, 8888].contains(&port)
        {
            return true;
        }
        if url.scheme() == "https"
            && port == 443
            && matches!(
                host,
                "api.hualong.online"
                    | "api.zhenapi.ai"
                    | "api.openai.com"
                    | "api.anthropic.com"
                    | "generativelanguage.googleapis.com"
                    | "openrouter.ai"
                    | "api.tavily.com"
                    | "api.exa.ai"
                    | "api.bochaai.com"
                    | "api.deepseek.com"
                    | "open.bigmodel.cn"
            )
        {
            return true;
        }
        let origin = url.origin();
        self.temporary
            .get(&origin)
            .is_some_and(|deadline| *deadline > Instant::now())
            || self
                .web_search
                .as_ref()
                .is_some_and(|search| search.origin == origin)
            || self
                .providers
                .iter()
                .any(|provider| provider.origin() == Some(origin.clone()))
    }
}

#[derive(Default)]
pub struct AiProviderTransport {
    config: Mutex<Config>,
    streams: stream::ActiveStreams,
}

impl AiProviderTransport {
    pub fn close_window(&self, label: &str) {
        self.streams.close_window(label);
    }

    fn config(&self) -> std::sync::MutexGuard<'_, Config> {
        self.config
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    fn is_allowed(&self, url: &Url) -> bool {
        self.config().allows(url)
    }
}

fn check_window(window: &WebviewWindow, allow_settings: bool) -> Result<(), String> {
    if window.label() != "main" && !(allow_settings && window.label() == "settings") {
        return Err("Unauthorized IPC sender".into());
    }
    window.state::<AppLock>().require_unlocked()
}

fn parse_url(raw: &str) -> Result<Url, String> {
    let url = Url::parse(raw).map_err(|_| "Invalid URL")?;
    if !matches!(url.scheme(), "https" | "http") {
        return Err("Only HTTP(S) URLs are allowed".into());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("User information in AI provider URLs is not allowed".into());
    }
    let host = url.host_str().ok_or("Invalid URL")?;
    if host.trim_end_matches('.') == "metadata.google.internal"
        || matches!(url.host(), Some(url::Host::Ipv4(ip)) if ip.is_link_local() || ip.is_unspecified())
        || matches!(url.host(), Some(url::Host::Ipv6(ip)) if ip.is_unicast_link_local() || ip.is_unspecified() || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_link_local() || ip.is_unspecified()))
    {
        return Err("URL host is not in the allowed list".into());
    }
    Ok(url)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    url: String,
    method: Option<String>,
    headers: Option<HashMap<String, String>>,
    body: Option<String>,
    provider_id: Option<String>,
    #[serde(default)]
    public_url: bool,
    #[serde(default)]
    follow_redirects: bool,
    #[serde(default, rename = "skipTLSVerify")]
    skip_tls: bool,
    request_id: Option<String>,
    idle_timeout_ms: Option<f64>,
}

fn decrypt(app: &AppHandle, stored: &str) -> Result<String, String> {
    if stored.starts_with(credentials::PREFIX) {
        credentials::unprotect(app, stored)
            .ok_or_else(|| "Unable to decrypt the AI provider credential".into())
    } else {
        Ok(stored.to_owned())
    }
}

struct Prepared {
    client: Client,
    allow_insecure: bool,
    url: Url,
    headers: header::HeaderMap,
    body: Option<String>,
}

impl Prepared {
    fn request(&self, method: Method) -> reqwest::RequestBuilder {
        let request = self
            .client
            .request(method, self.url.clone())
            .headers(self.headers.clone());
        if let Some(body) = &self.body {
            request.body(body.clone())
        } else {
            request
        }
    }
}

async fn prepare(window: &WebviewWindow, request: &mut Request) -> Result<Prepared, String> {
    let mut url = parse_url(&request.url)?;
    let transport = window.state::<AiProviderTransport>();
    let (provider, search) = {
        let config = transport.config();
        if !config.allows(&url) {
            return Err("URL host is not in the allowed list".into());
        }
        let provider = request.provider_id.as_deref().and_then(|id| {
            config
                .providers
                .iter()
                .find(|provider| provider.id == id)
                .cloned()
        });
        if provider
            .as_ref()
            .is_some_and(|provider| provider.origin() != Some(url.origin()))
        {
            return Err("URL does not match the configured AI provider".into());
        }
        let search = config
            .web_search
            .as_ref()
            .filter(|search| search.origin == url.origin())
            .cloned();
        (provider, search)
    };
    let mut inputs = request.headers.take().unwrap_or_default();
    let skip_tls = request.skip_tls || provider.as_ref().is_some_and(|provider| provider.skip_tls);
    let app = window.app_handle().clone();
    let (headers, patched_url) = tauri::async_runtime::spawn_blocking(move || {
        let raw_url = url.as_str();
        let has_model_placeholder =
            raw_url.contains(MODEL_KEY) || inputs.values().any(|header| header.contains(MODEL_KEY));
        if has_model_placeholder {
            let stored = provider
                .as_ref()
                .and_then(|provider| provider.api_key.as_deref())
                .ok_or("Missing AI provider credential")?;
            let key = zeroize::Zeroizing::new(decrypt(&app, stored)?);
            if key.is_empty() {
                return Err("Missing AI provider credential".into());
            }
            let key_in_url = utf8_percent_encode(&key, NON_ALPHANUMERIC).to_string();
            if raw_url.contains(MODEL_KEY) {
                let target = parse_url(&raw_url.replacen(MODEL_KEY, &key_in_url, 1))?;
                if target.origin() != url.origin() {
                    return Err(
                        "AI provider credential may only be used at its configured origin".into(),
                    );
                }
                url = target;
            }
            for value in inputs.values_mut() {
                *value = value.replacen(MODEL_KEY, &key, 1);
            }
        }
        if inputs.values().any(|header| header.contains(SEARCH_KEY)) {
            let stored = search
                .as_ref()
                .and_then(|search| search.key.as_deref())
                .ok_or("Missing web search credential")?;
            let key = zeroize::Zeroizing::new(decrypt(&app, stored)?);
            for value in inputs.values_mut() {
                *value = value.replacen(SEARCH_KEY, &key, 1);
            }
        }
        let mut headers = header::HeaderMap::new();
        for (name, value) in inputs {
            insert_header(&mut headers, &name, &value)?;
        }
        if let Some(provider) = provider {
            for (name, stored) in provider.custom_headers {
                let value = zeroize::Zeroizing::new(decrypt(&app, &stored)?);
                insert_header(&mut headers, &name, &value)?;
            }
        }
        Ok::<_, String>((headers, url))
    })
    .await
    .map_err(|_| "Could not prepare the AI provider request")??;
    window.state::<AppLock>().require_unlocked()?;
    let client = window
        .state::<NetworkProxy>()
        .client_for(ClientProfile::Ai { allow_insecure: skip_tls }, &patched_url)
        .await?;
    window.state::<AppLock>().require_unlocked()?;
    Ok(Prepared {
        client,
        allow_insecure: skip_tls,
        url: patched_url,
        headers,
        body: request.body.take(),
    })
}

fn insert_header(headers: &mut header::HeaderMap, name: &str, value: &str) -> Result<(), String> {
    let name = header::HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| "Invalid AI request header name")?;
    if matches!(
        name.as_str(),
        "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "upgrade"
            | "proxy-authorization"
            | "proxy-connection"
            | "te"
            | "trailer"
    ) {
        return Ok(());
    }
    let mut value =
        header::HeaderValue::from_str(value).map_err(|_| "Invalid AI request header value")?;
    value.set_sensitive(true);
    headers.insert(name, value);
    Ok(())
}

fn network_error(error: reqwest::Error) -> String {
    error.without_url().to_string()
}

async fn bounded_text(mut response: Response) -> Result<String, String> {
    let mut body = Vec::new();
    while let Some(chunk) = tokio::time::timeout(FETCH_IDLE, response.chunk())
        .await
        .map_err(|_| "Request timeout")?
        .map_err(network_error)?
    {
        if body.len() + chunk.len() > MAX_BODY {
            return Err("Response body exceeded maximum size (10MB)".into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(String::from_utf8_lossy(&body).into_owned())
}

async fn fetch(window: &WebviewWindow, mut input: Request) -> Result<Value, String> {
    check_window(window, true)?;
    if input.request_id.is_some() {
        return Err("Delegated Agent unavailable".into());
    }
    let method = Method::from_bytes(input.method.as_deref().unwrap_or("GET").as_bytes())
        .map_err(|_| "Invalid HTTP method")?;
    if input.public_url {
        return public_web::fetch(window, input, method).await;
    }
    if !matches!(
        method,
        Method::GET
            | Method::HEAD
            | Method::POST
            | Method::PUT
            | Method::PATCH
            | Method::DELETE
            | Method::OPTIONS
    ) {
        return Err("Invalid HTTP method".into());
    }
    let mut request = prepare(window, &mut input).await?;
    let mut redirects = if input.follow_redirects { 5 } else { 0 };
    loop {
        window.state::<AppLock>().require_unlocked()?;
        let response = tokio::time::timeout(FETCH_IDLE, request.request(method.clone()).send())
            .await
            .map_err(|_| "Request timeout")?
            .map_err(network_error)?;
        let status = response.status();
        if redirects > 0
            && status.is_redirection()
            && let Some(location) = response.headers().get(header::LOCATION)
        {
            let target = location
                .to_str()
                .ok()
                .and_then(|value| request.url.join(value).ok())
                .and_then(|target| parse_url(target.as_str()).ok())
                .ok_or("Redirect target is not allowed")?;
            if !window.state::<AiProviderTransport>().is_allowed(&target) {
                return Err("Redirect target is not allowed".into());
            }
            if target.origin() != request.url.origin() {
                if !matches!(method, Method::GET | Method::HEAD) || request.body.is_some() {
                    return Err("Redirect target is not allowed".into());
                }
                request.headers.clear();
                request.allow_insecure = false;
            }
            request.client = window
                .state::<NetworkProxy>()
                .client_for(
                    ClientProfile::Ai {
                        allow_insecure: request.allow_insecure,
                    },
                    &target,
                )
                .await?;
            request.url = target;
            redirects -= 1;
            continue;
        }
        let data = bounded_text(response).await?;
        return Ok(json!({ "ok": status.is_success(), "status": status.as_u16(), "data": data }));
    }
}

#[tauri::command]
pub fn ai_sync_providers(window: WebviewWindow, providers: Vec<Provider>) -> Value {
    if check_window(&window, true).is_err() {
        return json!({ "ok": false });
    }
    window.state::<AiProviderTransport>().config().providers = providers;
    json!({ "ok": true })
}

#[tauri::command]
pub fn ai_sync_web_search(
    window: WebviewWindow,
    api_host: Option<String>,
    api_key: Option<String>,
) -> Value {
    if check_window(&window, true).is_err() {
        return json!({ "ok": false });
    }
    window.state::<AiProviderTransport>().config().web_search =
        api_host.as_deref().and_then(|host| {
            parse_url(host).ok().map(|url| WebSearch {
                origin: url.origin(),
                key: api_key,
            })
        });
    json!({ "ok": true })
}

#[tauri::command]
pub fn ai_allowlist_add_host(window: WebviewWindow, base_url: String) -> Value {
    let result = check_window(&window, true).and_then(|_| parse_url(&base_url));
    match result {
        Ok(url) => {
            let transport = window.state::<AiProviderTransport>();
            let mut config = transport.config();
            let now = Instant::now();
            config.temporary.retain(|_, deadline| *deadline > now);
            config
                .temporary
                .insert(url.origin(), now + Duration::from_secs(30));
            json!({ "ok": true })
        }
        Err(error) => json!({ "ok": false, "error": error }),
    }
}

#[tauri::command]
pub async fn ai_fetch(window: WebviewWindow, request: Request) -> Value {
    fetch(&window, request).await.unwrap_or_else(|error| {
        json!({
            "ok": false, "status": 0, "data": "", "error": error,
        })
    })
}

#[tauri::command]
pub async fn ai_chat_stream(window: WebviewWindow, request: Request) -> Value {
    stream::start(window, request).await
}

#[tauri::command]
pub fn ai_chat_cancel(
    window: WebviewWindow,
    request_id: String,
    transport: State<'_, AiProviderTransport>,
) -> bool {
    window.label() == "main" && transport.streams.cancel(window.label(), &request_id)
}
