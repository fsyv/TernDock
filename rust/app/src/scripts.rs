use std::collections::HashMap;
use std::sync::Mutex;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};

mod codegen;
pub(crate) mod runs;

const MAX_STEPS: usize = 10_000;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Default)]
pub(crate) struct ScriptRecordings(Mutex<HashMap<(String, String), Recording>>);

struct Recording {
    started: DateTime<Utc>,
    previous: DateTime<Utc>,
    steps: Vec<Value>,
    bytes: usize,
}

impl Recording {
    fn new() -> Self {
        let now = Utc::now();
        Self {
            started: now,
            previous: now,
            steps: Vec::new(),
            bytes: 0,
        }
    }

    fn source(&self) -> String {
        codegen::script_source(
            &self.steps,
            &self.started.to_rfc3339_opts(SecondsFormat::Millis, true),
        )
    }

    fn append(&mut self, step: Value) -> bool {
        let now = Utc::now();
        let gap = (now - self.previous).num_milliseconds();
        let mut next = Vec::with_capacity(2);
        if step["type"] == "send" && gap > 1000 {
            next.push(json!({ "type": "sleep", "value": gap }));
        }
        next.push(step);
        let bytes = self.bytes
            + next
                .iter()
                .map(|step| step.to_string().len())
                .sum::<usize>();
        if self.steps.len() + next.len() > MAX_STEPS || bytes > MAX_BYTES {
            return false;
        }
        self.steps.extend(next);
        self.bytes = bytes;
        self.previous = now;
        self.steps.len() < MAX_STEPS && self.bytes < MAX_BYTES
    }
}

impl ScriptRecordings {
    pub(crate) fn close_window(&self, label: &str) {
        self.0
            .lock()
            .unwrap()
            .retain(|(owner, _), _| owner != label);
    }
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase")]
pub(crate) enum Request {
    Start,
    Stop,
    Append { step: Option<Value> },
}

#[tauri::command]
pub(crate) fn script_recording(
    window: WebviewWindow,
    session_id: String,
    request: Request,
) -> Result<Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if session_id.is_empty() && matches!(request, Request::Start) {
        return Err("sessionId required".into());
    }
    let key = (window.label().to_owned(), session_id);
    let state = window.state::<ScriptRecordings>();
    let mut recordings = state.0.lock().unwrap();
    Ok(match request {
        Request::Start => {
            recordings.insert(key, Recording::new());
            json!({ "ok": true })
        }
        Request::Stop => match recordings.remove(&key) {
            Some(recording) => json!({ "steps": recording.steps, "code": recording.source() }),
            None => json!({ "steps": [], "code": "" }),
        },
        Request::Append { step } => {
            let Some(recording) = recordings.get_mut(&key) else {
                return Ok(json!({ "ok": false, "error": "Recording not started" }));
            };
            let Some(step) = step.filter(Value::is_object) else {
                return Ok(json!({ "ok": false, "error": "Recording step is required" }));
            };
            if recording.append(step) {
                return Ok(json!({ "ok": true }));
            }
            let recording = recordings.remove(&key).unwrap();
            let code = if recording.steps.is_empty() {
                String::new()
            } else {
                recording.source()
            };
            json!({
                "ok": false, "stopped": true, "reason": "limit",
                "error": "Recording stopped because it reached the safety limit",
                "steps": recording.steps, "code": code,
            })
        }
    })
}
