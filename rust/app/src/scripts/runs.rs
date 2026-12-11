use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::sync::{Mutex as AsyncMutex, oneshot, watch};
use tokio_util::sync::CancellationToken;

use crate::{app_lock::AppLock, terminal::flow};

#[path = "runtime.rs"]
mod runtime;

const MAX_FINISHED: usize = 100;
const UPDATED: &str = "netcatty:script:runs-updated";

type SessionKey = (String, String);

#[derive(Default)]
pub(crate) struct ScriptRuns(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    runs: VecDeque<Arc<Run>>,
    queues: HashMap<SessionKey, Weak<AsyncMutex<()>>>,
    pending: HashMap<String, Pending>,
}

struct Pending {
    owner: String,
    dialog: bool,
    reply: oneshot::Sender<Result<Value, String>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Params {
    run_id: Option<String>,
    #[serde(default)]
    return_when_queued: bool,
    script_id: Option<String>,
    script_label: Option<String>,
    content: String,
    session_id: Option<String>,
    session_ids: Option<Vec<String>>,
    mode: Option<String>,
    permission_mode: Option<String>,
    #[serde(default)]
    session_meta: Value,
}

pub(super) struct Run {
    window: WebviewWindow,
    id: String,
    session: String,
    observer: bool,
    meta: Value,
    started: i64,
    view: Mutex<Value>,
    cancel: CancellationToken,
    paused: watch::Sender<bool>,
    done: CancellationToken,
}

impl Run {
    fn new(window: WebviewWindow, id: String, session: String, params: &Params) -> Self {
        let started = now();
        let view = json!({
            "runId": id, "sessionId": session, "scriptId": params.script_id, "scriptLabel": params.script_label,
            "startedAt": started, "status": "running", "progressMode": "activity", "logs": [],
        });
        Self {
            window,
            id,
            session,
            observer: params.permission_mode.as_deref() == Some("observer"),
            meta: params.session_meta.clone(),
            started,
            view: Mutex::new(view),
            cancel: CancellationToken::new(),
            paused: watch::channel(false).0,
            done: CancellationToken::new(),
        }
    }

    fn snapshot(&self) -> Value {
        let mut view = self.view.lock().unwrap().clone();
        view["elapsedMs"] =
            json!((view["endedAt"].as_i64().unwrap_or_else(now) - self.started).max(0));
        view
    }

    fn update(&self, patch: impl FnOnce(&mut Value)) {
        let mut view = self.view.lock().unwrap();
        patch(&mut view);
        drop(view);
        let runs = self.window.state::<ScriptRuns>();
        let _ = self.window.emit(
            UPDATED,
            json!({ "runs": runs.list(self.window.label(), None) }),
        );
    }

    fn activity(&self, label: &str) {
        let label: String = label.chars().take(80).collect();
        self.update(|view| view["activityLabel"] = json!(label));
    }

    async fn check_paused(&self) -> Result<(), String> {
        let mut paused = self.paused.subscribe();
        while *paused.borrow_and_update() {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => return Err("Stopped by user".into()),
                _ = paused.changed() => {},
            }
        }
        if self.cancel.is_cancelled() {
            return Err("Stopped by user".into());
        }
        self.window.state::<AppLock>().require_unlocked()
    }

    async fn request(
        &self,
        event: &str,
        mut payload: Value,
        dialog: bool,
        deadline: Duration,
    ) -> Result<Value, String> {
        let id = uuid::Uuid::new_v4().to_string();
        payload["requestId"] = json!(id);
        let (reply, receiver) = oneshot::channel();
        let state = self.window.state::<ScriptRuns>();
        state.0.lock().unwrap().pending.insert(
            id.clone(),
            Pending {
                owner: self.window.label().into(),
                dialog,
                reply,
            },
        );
        let sent = self
            .window
            .emit(event, payload)
            .map_err(|error| error.to_string());
        let result = if let Err(error) = sent {
            Err(error)
        } else {
            tokio::select! {
                biased;
                _ = self.cancel.cancelled() => Err("Stopped by user".into()),
                outcome = tokio::time::timeout(deadline, receiver) => match outcome {
                    Ok(Ok(reply)) => reply,
                    _ if dialog => Err("Dialog timed out".into()),
                    _ => Err("Screen snapshot unavailable".into()),
                },
            }
        };
        state.0.lock().unwrap().pending.remove(&id);
        result
    }
}

impl ScriptRuns {
    pub(crate) fn close_window(&self, label: &str) {
        let mut state = self.0.lock().unwrap();
        state.runs.retain(|run| {
            if run.window.label() != label {
                return true;
            }
            run.cancel.cancel();
            false
        });
        state.pending.retain(|_, request| request.owner != label);
        state.queues.retain(|(owner, _), _| owner != label);
    }

    fn list(&self, owner: &str, session: Option<&str>) -> Vec<Value> {
        self.0
            .lock()
            .unwrap()
            .runs
            .iter()
            .filter(|run| run.window.label() == owner && session.is_none_or(|id| run.session == id))
            .map(|run| run.snapshot())
            .collect()
    }
}

fn now() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn content_wrap(content: &str) -> String {
    let content = content.trim();
    static WRAPPED: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?m)^\(\s*async\s*(?:\(\s*\)\s*=>|function\s*\(\s*\)\s*\{)").unwrap()
    });
    static MAIN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\b(?:async\s+)?function\s+main\s*\(").unwrap()
    });
    static CALL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"\n\s*;?\s*await\s+main\s*\(\s*\)\s*;?\s*$").unwrap()
    });
    if WRAPPED.is_match(content) {
        return content.to_owned();
    }
    if MAIN.is_match(content) {
        let body = CALL.replace(content, "");
        return format!(
            "(async () => {{\n{}\nawait main();\n}})();",
            body.trim_end()
        );
    }
    format!("(async () => {{\n{content}\n}})();")
}

#[tauri::command]
pub(crate) async fn script_run(window: WebviewWindow, params: Params) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let sessions = params
        .session_ids
        .clone()
        .filter(|ids| !ids.is_empty())
        .unwrap_or_else(|| params.session_id.clone().into_iter().collect());
    if sessions.is_empty() {
        return Err("No target session for script run".into());
    }
    if params.content.trim().is_empty() {
        return Err("Script content is empty".into());
    }
    if params.run_id.is_some() && sessions.len() != 1 {
        return Err("A caller-provided runId requires exactly one target session".into());
    }
    if params.return_when_queued && sessions.len() != 1 {
        return Err("returnWhenQueued requires exactly one target session".into());
    }
    for id in &sessions {
        if flow::for_session(window.app_handle(), window.label(), id)
            .is_none_or(|flow| flow.closed())
        {
            return Err("Terminal session is not connected".into());
        }
    }
    let ids: Vec<_> = sessions
        .iter()
        .map(|_| {
            params
                .run_id
                .as_deref()
                .map(str::trim)
                .map(str::to_owned)
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string())
        })
        .collect();
    if ids.iter().any(|id| id.is_empty() || id.len() > 128) {
        return Err("Invalid script run id".into());
    }
    let state = window.state::<ScriptRuns>();
    let queued = {
        let mut registry = state.0.lock().unwrap();
        if let Some(id) = ids.iter().find(|id| {
            registry
                .runs
                .iter()
                .any(|run| run.window.label() == window.label() && run.id == **id)
        }) {
            return Err(format!("Script run id already exists: {id}"));
        }
        registry.queues.retain(|_, queue| queue.strong_count() > 0);
        let mut queued = Vec::with_capacity(ids.len());
        for (id, session) in ids.iter().zip(sessions) {
            let key = (window.label().to_owned(), session.clone());
            let queue = registry
                .queues
                .get(&key)
                .and_then(Weak::upgrade)
                .unwrap_or_else(|| Arc::new(AsyncMutex::new(())));
            registry.queues.insert(key, Arc::downgrade(&queue));
            let run = Arc::new(Run::new(window.clone(), id.clone(), session, &params));
            registry.runs.push_back(run.clone());
            queued.push((run, queue));
        }
        while registry
            .runs
            .iter()
            .filter(|run| run.done.is_cancelled())
            .count()
            > MAX_FINISHED
        {
            if let Some(index) = registry.runs.iter().position(|run| run.done.is_cancelled()) {
                registry.runs.remove(index);
            }
        }
        queued
    };
    let source: Arc<str> = content_wrap(&params.content).into();
    let sequential = params.mode.as_deref() == Some("sequential");
    let work = async move {
        let tasks = queued
            .into_iter()
            .map(|(run, queue)| execute(run, queue, source.clone()));
        if sequential {
            for task in tasks {
                task.await;
            }
        } else {
            futures_util::future::join_all(tasks).await;
        }
    };
    if params.return_when_queued {
        tauri::async_runtime::spawn(work);
    } else {
        work.await;
    }
    Ok(json!({ "runId": ids[0], "runIds": ids }))
}

async fn execute(run: Arc<Run>, queue: Arc<AsyncMutex<()>>, content: Arc<str>) {
    let result = async {
        let _slot = tokio::select! {
            biased;
            _ = run.cancel.cancelled() => return Err("Stopped by user".into()),
            slot = queue.lock() => slot,
        };
        run.check_paused().await?;
        run.activity("Running script");
        runtime::execute(run.clone(), content).await
    }
    .await;
    run.done.cancel();
    run.update(|view| {
        if let Err(error) = result {
            view["status"] = json!("failed");
            view["error"] = json!(error);
        } else {
            view["status"] = json!("completed");
        }
        view["endedAt"] = json!(now());
        view["waitingFor"] = Value::Null;
    });
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Control {
    Stop {
        run_id: String,
    },
    Pause {
        run_id: String,
    },
    Resume {
        run_id: String,
    },
    List {
        session_id: Option<String>,
    },
    Reply {
        request_id: String,
        dialog: bool,
        #[serde(default)]
        value: Value,
        #[serde(default)]
        cancelled: bool,
    },
}

#[tauri::command]
pub(crate) fn script_control(window: WebviewWindow, request: Control) -> Result<Value, String> {
    let state = window.state::<ScriptRuns>();
    let owner = window.label();
    match request {
        Control::List { session_id } => Ok(json!(state.list(owner, session_id.as_deref()))),
        Control::Reply {
            request_id,
            dialog,
            value,
            cancelled,
        } => {
            let mut registry = state.0.lock().unwrap();
            if !registry
                .pending
                .get(&request_id)
                .is_some_and(|pending| pending.owner == owner && pending.dialog == dialog)
            {
                return Ok(json!({ "ok": false }));
            }
            let pending = registry.pending.remove(&request_id).unwrap();
            let result = if cancelled {
                Err("Dialog cancelled".into())
            } else {
                Ok(value)
            };
            Ok(json!({ "ok": pending.reply.send(result).is_ok() }))
        }
        request => {
            let (id, paused) = match request {
                Control::Stop { run_id } => (run_id, None),
                Control::Pause { run_id } => (run_id, Some(true)),
                Control::Resume { run_id } => (run_id, Some(false)),
                _ => unreachable!("other script requests are handled above"),
            };
            let run = state
                .0
                .lock()
                .unwrap()
                .runs
                .iter()
                .find(|run| run.window.label() == owner && run.id == id && !run.done.is_cancelled())
                .cloned();
            if let Some(run) = run {
                if let Some(paused) = paused {
                    run.paused.send_replace(paused);
                    run.update(|view| {
                        view["status"] = json!(if paused { "paused" } else { "running" })
                    });
                } else {
                    run.cancel.cancel();
                }
                return Ok(json!({ "ok": true }));
            }
            Ok(json!({ "ok": false }))
        }
    }
}
