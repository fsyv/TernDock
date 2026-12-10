mod transport;

use std::time::Duration;

use aws_sdk_s3::Client;
use aws_sdk_s3::config::{
    ConfigBag, Credentials, Intercept, Region, RequestChecksumCalculation,
    ResponseChecksumValidation, RuntimeComponents, timeout::TimeoutConfig,
};
use aws_sdk_s3::error::{ProvideErrorMetadata, SdkError};
use aws_smithy_runtime_api::client::interceptors::context::BeforeTransmitInterceptorContextMut;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use url::Url;

use super::DEFAULT_FILE;
use crate::app_lock::AppLock;
use crate::http_network_proxy::{NetworkProxy, Routing};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const READ_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Config {
    endpoint: String,
    region: String,
    bucket: String,
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
    prefix: Option<String>,
    force_path_style: Option<bool>,
    allow_insecure: Option<bool>,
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

    fn error(self, detail: impl std::fmt::Display) -> String {
        format!("S3 {} failed: {detail}", self.name())
    }
}

fn endpoint(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    let endpoint = if trimmed.contains("://") {
        Url::parse(trimmed)
    } else {
        Url::parse(&format!("https://{trimmed}"))
    }
    .map_err(|_| "Invalid S3 endpoint")?;
    if !matches!(endpoint.scheme(), "http" | "https")
        || !endpoint.username().is_empty()
        || endpoint.password().is_some()
    {
        return Err("Invalid S3 endpoint".into());
    }
    Ok(endpoint)
}

#[derive(Debug)]
struct VirtualHostBasePath {
    host: String,
    base_path: String,
}

impl Intercept for VirtualHostBasePath {
    fn name(&self) -> &'static str {
        "NetcattyVirtualHostBasePath"
    }

    fn modify_before_signing(
        &self,
        context: &mut BeforeTransmitInterceptorContextMut<'_>,
        _runtime: &RuntimeComponents,
        _config: &mut ConfigBag,
    ) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
        let request = context.request_mut();
        let uri: http::Uri = request.uri().parse()?;
        if uri.host() != Some(self.host.as_str()) {
            return Ok(());
        }
        let Some(rest) = uri
            .path_and_query()
            .and_then(|value| value.as_str().strip_prefix(&self.base_path))
        else {
            return Ok(());
        };
        // The original SDK appends the object path to a non-root virtual endpoint
        // as configured, even when the base already ends with a slash.
        let path: http::uri::PathAndQuery = format!("{}/{rest}", self.base_path).parse()?;
        let mut parts = uri.into_parts();
        parts.path_and_query = Some(path);
        request.set_uri(http::Uri::from_parts(parts)?.to_string())?;
        Ok(())
    }
}

impl Config {
    fn object_key(&self) -> String {
        let prefix = self
            .prefix
            .as_deref()
            .unwrap_or("")
            .trim()
            .trim_matches('/');
        if prefix.is_empty() {
            DEFAULT_FILE.to_owned()
        } else {
            format!("{prefix}/{DEFAULT_FILE}")
        }
    }

    async fn client(&self, routing: Routing) -> Result<Client, String> {
        let mut endpoint = endpoint(&self.endpoint)?;
        let timeout = TimeoutConfig::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build();
        let transport = transport::client(
            routing.for_url(&endpoint).await,
            endpoint.scheme() == "https" && self.allow_insecure.unwrap_or(false),
        );
        let credentials = Credentials::new(
            &self.access_key_id,
            &self.secret_access_key,
            self.session_token.clone(),
            None,
            "Netcatty",
        );
        // Optional checksum extensions can fail on S3-compatible services. SigV4 still
        // authenticates the entire request, including the SHA-256 hash of a PUT body.
        let force_path_style = self.force_path_style.unwrap_or(true);
        if force_path_style && !endpoint.path().ends_with('/') {
            endpoint
                .path_segments_mut()
                .expect("validated HTTP endpoint")
                .push("");
        }
        let mut config = aws_sdk_s3::Config::builder()
            .behavior_version_latest()
            .region(Region::new(self.region.clone()))
            .endpoint_url(endpoint.as_str())
            .force_path_style(force_path_style)
            .credentials_provider(credentials)
            .request_checksum_calculation(RequestChecksumCalculation::WhenRequired)
            .response_checksum_validation(ResponseChecksumValidation::WhenRequired)
            .timeout_config(timeout)
            .http_client(transport);
        let base_path = endpoint.path();
        if !force_path_style
            && base_path.len() > 1
            && base_path.ends_with('/')
            && let Some(host) = endpoint.host_str()
        {
            config = config.interceptor(VirtualHostBasePath {
                host: format!("{}.{host}", self.bucket),
                base_path: base_path.to_owned(),
            });
        }
        Ok(Client::from_conf(config.build()))
    }
}

fn status(error: &SdkError<impl ProvideErrorMetadata>) -> Option<u16> {
    error
        .raw_response()
        .map(|response| response.status().as_u16())
}

fn error_detail(error: &SdkError<impl ProvideErrorMetadata>) -> String {
    if let Some(detail) = error
        .as_service_error()
        .and_then(|error| error.message().or_else(|| error.code()))
    {
        return detail.into();
    }
    status(error).map_or_else(|| error.to_string(), |status| format!("HTTP {status}"))
}

async fn run(
    proxy: &NetworkProxy,
    operation: Operation,
    config: Config,
    synced_file: Option<Value>,
) -> Result<Value, String> {
    let key = config.object_key();
    let routing = proxy.routing().map_err(|error| operation.error(error))?;
    let client = config
        .client(routing)
        .await
        .map_err(|error| operation.error(error))?;
    let bucket = config.bucket;
    match operation {
        Operation::Initialize => {
            let result = client.head_object().bucket(bucket).key(&key).send().await;
            match result {
                Ok(_) => (),
                Err(error) => match status(&error) {
                    Some(404) => (),
                    Some(403) => return Err("S3 access denied".into()),
                    _ => return Err(operation.error(error_detail(&error))),
                },
            };
            Ok(json!({ "resourceId": key }))
        }
        Operation::Upload => {
            let file = synced_file.ok_or_else(|| operation.error("Missing syncedFile"))?;
            let body = serde_json::to_vec(&file).map_err(|error| operation.error(error))?;
            client
                .put_object()
                .bucket(bucket)
                .key(&key)
                .content_type("application/json")
                .body(body.into())
                .send()
                .await
                .map_err(|error| operation.error(error_detail(&error)))?;
            Ok(json!({ "resourceId": key }))
        }
        Operation::Download => {
            let result = client.get_object().bucket(bucket).key(key).send().await;
            let object = match result {
                Ok(object) => object,
                Err(error) if status(&error) == Some(404) => {
                    return Ok(json!({ "syncedFile": null }));
                }
                Err(error) => return Err(operation.error(error_detail(&error))),
            };
            let bytes = object
                .body
                .collect()
                .await
                .map_err(|error| operation.error(error))?
                .into_bytes();
            let file: Value = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).map_err(|error| operation.error(error))?
            };
            Ok(json!({ "syncedFile": file }))
        }
        Operation::Delete => {
            let result = client.delete_object().bucket(bucket).key(key).send().await;
            if let Err(error) = result
                && status(&error) != Some(404)
            {
                return Err(operation.error(error_detail(&error)));
            }
            Ok(json!({ "ok": true }))
        }
    }
}

#[tauri::command]
pub async fn s3_sync(
    window: WebviewWindow,
    operation: Operation,
    config: Option<Config>,
    synced_file: Option<Value>,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    run(
        &window.state::<NetworkProxy>(),
        operation,
        config.ok_or("Missing S3 config")?,
        synced_file,
    )
    .await
}
