use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use rquickjs::{AsyncContext, AsyncRuntime, CatchResultExt, Function, function::Async};
use serde_json::{Value, json};
use tauri::{Emitter, Manager};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex as AsyncMutex, Notify, Semaphore, broadcast};
use tokio_util::sync::CancellationToken;

use super::{Run, now};
use crate::terminal::flow::{self, OutputFlow};

const MAX_TRANSCRIPT: usize = 500_000;
const MAX_HEAP: usize = 80 * 1024 * 1024;
const UNRESPONSIVE: Duration = Duration::from_secs(5);

static CONTROLS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-_])").unwrap()
});

struct RuntimeHost {
    run: Arc<Run>,
    flow: Arc<OutputFlow>,
    transcript: Mutex<Transcript>,
    changed: Notify,
    log: AsyncMutex<Option<tokio::fs::File>>,
    requests: Semaphore,
    heartbeat: Arc<Mutex<Instant>>,
}

#[derive(Default)]
struct Transcript {
    output: String,
    revision: u64,
}

pub(super) async fn execute(run: Arc<Run>, content: Arc<str>) -> Result<(), String> {
    let flow = flow::for_session(run.window.app_handle(), run.window.label(), &run.session)
        .filter(|flow| !flow.closed())
        .ok_or("Terminal session is not connected")?;
    let output = flow.subscribe();
    let heartbeat = Arc::new(Mutex::new(Instant::now()));
    let host = Arc::new(RuntimeHost {
        run: run.clone(),
        flow,
        transcript: Mutex::new(Transcript::default()),
        changed: Notify::new(),
        log: AsyncMutex::new(None),
        requests: Semaphore::new(128),
        heartbeat: heartbeat.clone(),
    });
    let finish_capture = CancellationToken::new();
    let capture =
        tauri::async_runtime::spawn(collect(host.clone(), output, finish_capture.clone()));
    let result = evaluate(host.clone(), content, heartbeat).await;
    finish_capture.cancel();
    let capture_result = capture.await.map_err(|error| error.to_string())?;
    let log_result = host.stop_log().await;
    result.and(capture_result).and(log_result)
}

async fn evaluate(
    host: Arc<RuntimeHost>,
    content: Arc<str>,
    heartbeat: Arc<Mutex<Instant>>,
) -> Result<(), String> {
    let snapshot = host.snapshot().await;
    if let Some(lines) = snapshot["lines"].as_array() {
        let mut transcript = host.transcript.lock().unwrap();
        if transcript.output.is_empty() {
            transcript.output = lines
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n");
        }
    }
    *heartbeat.lock().unwrap() = Instant::now();
    let runtime = AsyncRuntime::new().map_err(|error| error.to_string())?;
    runtime.set_memory_limit(MAX_HEAP).await;
    runtime.set_max_stack_size(768 * 1024).await;
    let cancel = host.run.cancel.clone();
    let interrupt_cancel = cancel.clone();
    let interrupted = heartbeat.clone();
    runtime
        .set_interrupt_handler(Some(Box::new(move || {
            interrupt_cancel.is_cancelled() || interrupted.lock().unwrap().elapsed() >= UNRESPONSIVE
        })))
        .await;
    let context = AsyncContext::full(&runtime)
        .await
        .map_err(|error| error.to_string())?;

    let initial = serde_json::to_string(&json!({
        "session": host.run.meta, "screen": snapshot,
        "version": host.run.window.app_handle().package_info().version.to_string(),
    }))
    .map_err(|error| error.to_string())?;
    let evaluate = context.async_with(async |ctx| {
        let native = Function::new(
            ctx.clone(),
            Async(move |method: String, input: String| {
                let host = host.clone();
                async move { host.call(&method, &input).await }
            }),
        )
        .catch(&ctx)
        .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__netcattyHost", native)
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        ctx.globals()
            .set("__netcattyInitial", initial)
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(include_str!("runtime.js"))
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let result: rquickjs::Value = ctx
            .eval(content.as_bytes())
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        if let Some(promise) = result.into_promise() {
            promise
                .into_future::<rquickjs::Value>()
                .await
                .catch(&ctx)
                .map_err(|error| error.to_string())?;
        }
        let finish: Function = ctx
            .globals()
            .get("__netcattyFlush")
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let pending: rquickjs::Promise = finish
            .call(())
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        pending
            .into_future::<()>()
            .await
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        Ok(())
    });
    let result = tokio::select! {
        biased;
        _ = cancel.cancelled() => Err("Stopped by user".into()),
        result = evaluate => result.map_err(|error| error.to_string()).and_then(|result| result),
    };
    if cancel.is_cancelled() {
        return Err("Stopped by user".into());
    }
    if result.is_err() && heartbeat.lock().unwrap().elapsed() >= UNRESPONSIVE {
        return Err("Script became unresponsive".into());
    }
    result
}

async fn collect(
    host: Arc<RuntimeHost>,
    mut output: broadcast::Receiver<Arc<str>>,
    finish: CancellationToken,
) -> Result<(), String> {
    loop {
        tokio::select! {
            biased;
            _ = finish.cancelled() => {
                for _ in 0..128 {
                    let Ok(message) = output.try_recv() else { break; };
                    host.on_output(&message).await?;
                }
                break;
            },
            message = output.recv() => match message {
                Ok(message) => host.on_output(&message).await?,
                Err(broadcast::error::RecvError::Lagged(_)) => {
                    if host.log.lock().await.is_some() {
                        return Err("Script recording could not keep up with the terminal".into());
                    }
                },
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
    Ok(())
}

impl RuntimeHost {
    async fn on_output(&self, output: &str) -> Result<(), String> {
        if !self.flow.accepts(self.run.window.label()) {
            return Err("The terminal moved to another window".into());
        }
        if let Some(log) = self.log.lock().await.as_mut() {
            log.write_all(output.as_bytes())
                .await
                .map_err(|error| error.to_string())?;
        }
        {
            let mut transcript = self.transcript.lock().unwrap();
            transcript.output.push_str(output);
            if transcript.output.len() > MAX_TRANSCRIPT {
                let end = transcript
                    .output
                    .ceil_char_boundary(transcript.output.len() - MAX_TRANSCRIPT);
                transcript.output.drain(..end);
            }
            transcript.revision += 1;
        }
        self.changed.notify_waiters();
        Ok(())
    }

    async fn call(&self, method: &str, input: &str) -> rquickjs::Result<String> {
        let response = async {
            let _permit = self
                .requests
                .try_acquire()
                .map_err(|_| "Script exceeded the pending host request limit")?;
            let arguments: Vec<Value> =
                serde_json::from_str(input).map_err(|error| error.to_string())?;
            self.run.check_paused().await?;
            self.dispatch(method, &arguments).await
        }
        .await;
        *self.heartbeat.lock().unwrap() = Instant::now();
        Ok(match response {
            Ok(value) => json!({"value": value}),
            Err(error) => json!({"error": error}),
        }
        .to_string())
    }

    async fn dispatch(&self, method: &str, args: &[Value]) -> Result<Value, String> {
        if !self.flow.accepts(self.run.window.label()) {
            return Err("The terminal moved to another window".into());
        }
        let argument = |index| args.get(index).unwrap_or(&Value::Null);
        let text = |index| argument(index).as_str().unwrap_or_default();
        let milliseconds = |index, default| argument(index).as_u64().unwrap_or(default);
        if self.run.observer
            && matches!(
                method,
                "screen.send"
                    | "screen.sendLine"
                    | "screen.clear"
                    | "session.startLog"
                    | "session.disconnect"
            )
        {
            return Err(format!("{method} is unavailable in observer mode"));
        }
        match method {
            "screen.send" | "screen.sendLine" => {
                let sensitive = argument(1).as_bool().unwrap_or(false);
                self.run.activity(if sensitive {
                    "Sending sensitive input"
                } else {
                    "Sending terminal input"
                });
                self.transcript.lock().unwrap().output.clear();
                if !text(0).is_empty() {
                    self.send(text(0), sensitive).await?;
                }
                if method == "screen.sendLine" {
                    self.wait(Duration::from_millis(30)).await?;
                    self.send("\r", sensitive).await?;
                }
            }
            "screen.clear" => self.send("\x1b[2J\x1b[H", false).await?,
            "screen.snapshot" => return Ok(self.snapshot().await),
            "screen.output" => {
                let transcript = self.transcript.lock().unwrap();
                return Ok(
                    json!({ "text": CONTROLS.replace_all(&transcript.output, ""), "revision": transcript.revision, "closed": self.flow.closed() }),
                );
            }
            "screen.waitChanged" => {
                let changed = self.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                let revision = self.transcript.lock().unwrap().revision;
                if revision == milliseconds(0, 0) && !self.flow.closed() {
                    tokio::select! {
                        biased;
                        _ = self.run.cancel.cancelled() => return Err("Stopped by user".into()),
                        _ = changed => {},
                        _ = tokio::time::sleep(Duration::from_millis(milliseconds(1, 100).min(250))) => {},
                    }
                }
            }
            "screen.waiting" => self
                .run
                .update(|view| view["waitingFor"] = argument(0).clone()),
            "session.sleep" => {
                self.run.activity("Waiting");
                self.wait(Duration::from_millis(milliseconds(0, 0))).await?;
            }
            "session.disconnect" => {
                crate::terminal::close_local(
                    self.run.window.clone(),
                    self.run.session.clone(),
                    None,
                )
                .await?
            }
            "session.startLog" => self.start_log(text(0)).await?,
            "session.stopLog" => self.stop_log().await?,
            "dialog" => {
                let kind = text(0);
                let mut payload = argument(1).clone();
                payload["type"] = json!(kind);
                return self
                    .run
                    .request(
                        "netcatty:script:dialog-request",
                        payload,
                        true,
                        Duration::from_secs(120),
                    )
                    .await;
            }
            "log" => {
                let message: String = text(0).chars().take(4096).collect();
                self.run.update(|view| {
                    let logs = view["logs"].as_array_mut().unwrap();
                    if logs.len() >= 200 {
                        logs.remove(0);
                    }
                    logs.push(json!({ "at": now(), "message": message }));
                });
            }
            "progress.start" => self.run.update(|view| {
                view["progressMode"] = json!("determinate");
                view["progressLabel"] = json!(text(0));
                view["progressCurrent"] = json!(0);
                view["progressTotal"] = json!(milliseconds(1, 1).max(1));
            }),
            "progress.set" | "progress.step" | "progress.done" => self.run.update(|view| {
                let total = view["progressTotal"].as_u64().unwrap_or(1);
                let previous = view["progressCurrent"].as_u64().unwrap_or(0);
                let current = match method {
                    "progress.set" => milliseconds(0, previous),
                    "progress.step" => previous.saturating_add(1),
                    _ => total,
                };
                let detail = text(usize::from(method == "progress.set"));
                view["progressCurrent"] = json!(current.min(total));
                if !detail.is_empty() {
                    view["activityLabel"] = json!(detail);
                }
            }),
            _ => return Err("Unknown script operation".into()),
        }
        Ok(Value::Null)
    }

    async fn send(&self, text: &str, sensitive: bool) -> Result<(), String> {
        self.run.check_paused().await?;
        let session = &self.run.session;
        let window = &self.run.window;
        if !self.flow.accepts(window.label()) || self.flow.closed() {
            return Err("Terminal session is not connected".into());
        }
        if !sensitive {
            let _ = window.emit(
                "netcatty:script:session-input",
                json!({ "sessionId": session, "data": text }),
            );
        }
        let bytes = text.as_bytes().to_vec();
        if window
            .state::<crate::stream_terminal::StreamSessions>()
            .get(window.label(), session)
            .is_some()
        {
            crate::stream_terminal::write_stream(
                window.clone(),
                session.clone(),
                bytes,
                false,
                true,
                None,
            )
            .await
        } else {
            crate::terminal::write_local(window.clone(), session.clone(), bytes).await
        }
    }

    async fn wait(&self, duration: Duration) -> Result<(), String> {
        tokio::select! {
            biased;
            _ = self.run.cancel.cancelled() => Err("Stopped by user".into()),
            _ = tokio::time::sleep(duration) => Ok(()),
        }
    }

    async fn snapshot(&self) -> Value {
        let result = self
            .run
            .request(
                "netcatty:script:screen-snapshot-request",
                json!({ "sessionId": self.run.session }),
                false,
                Duration::from_millis(350),
            )
            .await;
        if let Ok(snapshot) = result
            && snapshot["lines"].is_array()
        {
            return snapshot;
        }
        let transcript = self.transcript.lock().unwrap();
        let text = CONTROLS.replace_all(&transcript.output, "");
        let lines: Vec<_> = text.lines().collect();
        json!({ "lines": lines, "currentRow": lines.len().saturating_sub(1), "rows": 24, "cols": 80 })
    }

    async fn start_log(&self, path: &str) -> Result<(), String> {
        let mut log = self.log.lock().await;
        if log.is_some() {
            return Err("A script log is already open".into());
        }
        let path = if path.is_empty() {
            self.run
                .window
                .app_handle()
                .path()
                .document_dir()
                .map_err(|error| error.to_string())?
                .join(format!("netcatty-script-{}.log", now()))
        } else {
            std::path::absolute(path).map_err(|error| error.to_string())?
        };
        let file = tokio::fs::File::create(path)
            .await
            .map_err(|error| error.to_string())?;
        *log = Some(file);
        Ok(())
    }

    async fn stop_log(&self) -> Result<(), String> {
        if let Some(mut file) = self.log.lock().await.take() {
            file.flush().await.map_err(|error| error.to_string())?;
            file.sync_all().await.map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}
