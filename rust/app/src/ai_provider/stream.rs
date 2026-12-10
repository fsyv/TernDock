use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use reqwest::{Method, Response};
use serde_json::{Value, json};
use tauri::{Emitter, EventTarget, Manager, WebviewWindow};
use tokio::sync::oneshot;
use tokio::time::{Instant, sleep_until, timeout};
use uuid::Uuid;

use super::{AiProviderTransport, MAX_BODY, Request, check_window, network_error, prepare};

const ERROR_BODY_LIMIT: usize = 64 * 1024;
const STREAM_EVENT: &str = "netcatty:ai:stream";
struct Pending {
    generation: Uuid,
    send: Option<oneshot::Sender<()>>,
}

type WindowRequests = HashMap<String, HashMap<String, Pending>>;

#[derive(Clone, Default)]
pub struct ActiveStreams(Arc<Mutex<WindowRequests>>);

impl ActiveStreams {
    pub fn cancel(&self, label: &str, id: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get_mut(label)
            .and_then(|requests| requests.get_mut(id))
            .and_then(|pending| pending.send.take())
            .is_some_and(|send| send.send(()).is_ok())
    }

    pub fn close_window(&self, label: &str) {
        self.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(label);
    }

    fn register(&self, label: &str, id: &str, idle_ms: Option<f64>) -> Result<Job, String> {
        let mut windows = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let requests = windows.entry(label.to_owned()).or_default();
        if requests.contains_key(id) {
            return Err("AI stream request already exists".into());
        }
        let (send, cancel) = oneshot::channel();
        let generation = Uuid::new_v4();
        requests.insert(
            id.to_owned(),
            Pending {
                generation,
                send: Some(send),
            },
        );
        let idle = Duration::from_millis(
            idle_ms
                .filter(|ms| ms.is_finite())
                .unwrap_or(120_000.0)
                .clamp(1.0, 86_400_000.0) as u64,
        );
        let total = Duration::from_secs(1800).max(idle + Duration::from_secs(90));
        Ok(Job {
            streams: self.clone(),
            window: label.to_owned(),
            id: id.to_owned(),
            generation,
            cancel,
            idle,
            total,
            deadline: Instant::now() + total,
        })
    }
}

struct Job {
    streams: ActiveStreams,
    window: String,
    id: String,
    generation: Uuid,
    cancel: oneshot::Receiver<()>,
    idle: Duration,
    total: Duration,
    deadline: Instant,
}

impl Drop for Job {
    fn drop(&mut self) {
        let mut windows = self
            .streams
            .0
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(requests) = windows.get_mut(&self.window) {
            if requests
                .get(&self.id)
                .is_some_and(|pending| pending.generation == self.generation)
            {
                requests.remove(&self.id);
            }
            if requests.is_empty() {
                windows.remove(&self.window);
            }
        }
    }
}

enum Failure {
    Cancelled,
    Error(String),
}

impl Failure {
    fn message(&self) -> &str {
        match self {
            Self::Cancelled => "Aborted",
            Self::Error(message) => message,
        }
    }
}

impl Job {
    async fn wait<T>(
        &mut self,
        task: impl Future<Output = Result<T, String>>,
    ) -> Result<T, Failure> {
        tokio::select! {
            biased;
            _ = &mut self.cancel => Err(Failure::Cancelled),
            _ = sleep_until(self.deadline) => Err(Failure::Error(format!(
                "AI stream total deadline exceeded after {} ms", self.total.as_millis()
            ))),
            result = timeout(self.idle, task) => result
                .map_err(|_| Failure::Error(format!("AI stream idle deadline exceeded after {} ms", self.idle.as_millis())))?
                .map_err(Failure::Error),
        }
    }

    fn event(&self, window: &WebviewWindow, kind: &str, value: Option<&str>) {
        let _ = window.emit_to(
            EventTarget::webview_window(&self.window),
            STREAM_EVENT,
            json!({ "kind": kind, "requestId": self.id, "value": value }),
        );
    }

    fn failure(&self, window: &WebviewWindow, error: Failure) -> Value {
        self.event(window, "error", Some(error.message()));
        json!({
            "ok": false,
            "error": error.message(),
            "aborted": matches!(error, Failure::Cancelled),
        })
    }
}

pub(super) async fn start(window: WebviewWindow, mut input: Request) -> Value {
    if let Err(error) = check_window(&window, false) {
        return json!({ "ok": false, "error": error });
    }
    let Some(request_id) = input
        .request_id
        .take()
        .filter(|id| !id.is_empty() && id.len() <= 256)
    else {
        return json!({ "ok": false, "error": "Invalid AI stream request ID" });
    };
    if request_id.starts_with("agent-model_") || request_id.starts_with("plugin-model_") {
        return json!({ "ok": false, "error": "Delegated Agent unavailable" });
    }
    let transport = window.state::<AiProviderTransport>();
    let mut job =
        match transport
            .streams
            .register(window.label(), &request_id, input.idle_timeout_ms)
        {
            Ok(job) => job,
            Err(error) => return json!({ "ok": false, "error": error }),
        };
    let response = job
        .wait(async {
            let prepared = prepare(&window, &mut input).await?;
            prepared
                .request(Method::POST)
                .send()
                .await
                .map_err(network_error)
        })
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => return job.failure(&window, error),
    };
    let status = response.status();
    if !status.is_success() {
        return error_response(&window, job, response).await;
    }
    tauri::async_runtime::spawn(async move {
        let mut job = job;
        match deliver(&window, &mut job, response).await {
            Ok(()) => job.event(&window, "end", None),
            Err(error) => job.event(&window, "error", Some(error.message())),
        }
    });
    json!({ "ok": true, "statusCode": status.as_u16(), "statusText": status.canonical_reason().unwrap_or("") })
}

async fn error_response(window: &WebviewWindow, mut job: Job, mut response: Response) -> Value {
    let status = response.status();
    let mut bytes = Vec::new();
    loop {
        match job
            .wait(async { response.chunk().await.map_err(network_error) })
            .await
        {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= ERROR_BODY_LIMIT => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(Some(_)) => {
                return job.failure(
                    window,
                    Failure::Error(format!(
                        "AI error response exceeded maximum size ({ERROR_BODY_LIMIT} bytes)"
                    )),
                );
            }
            Ok(None) => break,
            Err(error) => return job.failure(window, error),
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let json = serde_json::from_str::<Value>(&text).ok();
    let detail = json
        .as_ref()
        .and_then(|json| {
            [
                json["error"]["message"].as_str(),
                json["message"].as_str(),
                json["detail"].as_str(),
            ]
            .into_iter()
            .flatten()
            .find(|text| !text.is_empty())
        })
        .map(str::to_owned)
        .unwrap_or_else(|| {
            if text.trim().is_empty() {
                status.canonical_reason().unwrap_or("").to_owned()
            } else {
                text.chars().take(500).collect()
            }
        });
    job.event(
        window,
        "error",
        Some(&format!("HTTP {}: {detail}", status.as_u16())),
    );
    json!({ "ok": true, "statusCode": status.as_u16(), "statusText": format!("{} {detail}", status.as_u16()) })
}

fn emit_line(window: &WebviewWindow, job: &Job, line: &[u8]) {
    let line = String::from_utf8_lossy(line);
    let trimmed =
        line.trim_matches(|character: char| character == '\u{feff}' || character.is_whitespace());
    if let Some(payload) = trimmed.strip_prefix("data:") {
        job.event(
            window,
            "data",
            Some(payload.strip_prefix(' ').unwrap_or(payload)),
        );
    }
}

async fn deliver(
    window: &WebviewWindow,
    job: &mut Job,
    mut response: Response,
) -> Result<(), Failure> {
    let mut buffer = Vec::new();
    loop {
        let chunk = job
            .wait(async { response.chunk().await.map_err(network_error) })
            .await?;
        check_window(window, false).map_err(Failure::Error)?;
        let Some(chunk) = chunk else {
            emit_line(window, job, &buffer);
            return Ok(());
        };
        if buffer.len() + chunk.len() > MAX_BODY {
            return Err(Failure::Error(
                "Stream buffer exceeded maximum size (10MB)".into(),
            ));
        }
        let start = buffer.len();
        buffer.extend_from_slice(&chunk);
        let mut consumed = 0;
        for (offset, byte) in buffer[start..].iter().enumerate() {
            if *byte == b'\n' {
                let end = start + offset;
                emit_line(window, job, &buffer[consumed..end]);
                consumed = end + 1;
            }
        }
        buffer.drain(..consumed);
    }
}
