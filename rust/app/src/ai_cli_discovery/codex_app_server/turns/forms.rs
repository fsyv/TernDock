use std::{collections::HashMap, sync::Mutex, time::Duration};

use rquickjs::{Context, Runtime};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::sync::oneshot;

use super::{Active, Request, Turns, event, verify};

const MAX_FORM_BYTES: usize = 65_536;
const FORM_TIMEOUT: Duration = Duration::from_secs(120);
const ORIGINAL_QUESTIONS: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../electron/bridges/aiBridge/sdk/structuredQuestion.cjs"
));

#[derive(Default)]
pub(super) struct Forms(Mutex<HashMap<String, Pending>>);

struct Pending {
    owner: String,
    questions: Option<Value>,
    response: oneshot::Sender<Reply>,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Action {
    Accept,
    Decline,
    Cancel,
}

pub(super) struct Reply {
    pub(super) action: Action,
    pub(super) content: Value,
}

struct Prompt<'a> {
    forms: &'a Forms,
    output: &'a Channel<Value>,
    id: String,
}

impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        self.forms.0.lock().unwrap().remove(&self.id);
        let _ = event(
            self.output,
            json!({
                "type":"elicitation-complete", "notification":{"elicitationId":self.id},
            }),
        );
    }
}

#[tauri::command]
pub(crate) fn sdk_agent_elicitation(
    window: WebviewWindow,
    elicitation_id: String,
    action: Action,
    content: Option<Value>,
) -> Value {
    match respond(
        &window,
        &elicitation_id,
        action,
        content.unwrap_or(Value::Null),
    ) {
        Ok(()) => json!({"ok":true}),
        Err(error) => json!({"ok":false,"error":error}),
    }
}

fn respond(window: &WebviewWindow, id: &str, action: Action, content: Value) -> Result<(), String> {
    verify(window)?;
    if action == Action::Accept
        && (!content.is_object() || content.to_string().len() > MAX_FORM_BYTES)
    {
        return Err("Invalid CodeBuddy form response".into());
    }
    let state = window.state::<Turns>();
    let mut forms = state.4.0.lock().unwrap();
    let pending = forms
        .get(id)
        .filter(|pending| pending.owner == window.label())
        .ok_or("CodeBuddy form is no longer pending")?;
    if action == Action::Accept
        && let Some(questions) = pending.questions.as_ref()
    {
        let result = original("answers", questions, &content)?;
        if result["outcome"] != "accepted" {
            return Err("Complete the requested CodeBuddy questions".into());
        }
    }
    forms
        .remove(id)
        .unwrap()
        .response
        .send(Reply { action, content })
        .map_err(|_| "CodeBuddy form is no longer pending".into())
}

pub(super) async fn ask(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
    form: Value,
    questions: Option<&Value>,
) -> Result<Reply, String> {
    let cancelled = Reply {
        action: Action::Cancel,
        content: Value::Null,
    };
    if !form["requestedSchema"].is_object() || form.to_string().len() > MAX_FORM_BYTES {
        return Ok(cancelled);
    }
    let state = window.state::<Turns>();
    let id = format!("codebuddy_{}", uuid::Uuid::new_v4());
    let (response, receive) = oneshot::channel();
    state.4.0.lock().unwrap().insert(
        id.clone(),
        Pending {
            owner: window.label().into(),
            questions: questions.cloned(),
            response,
        },
    );
    let _prompt = Prompt {
        forms: &state.4,
        output,
        id: id.clone(),
    };
    event(
        output,
        json!({"type":"elicitation-create", "elicitationId":id,"request":form}),
    )?;
    let reply = tokio::select! {
        biased;
        _ = turn.interrupt.cancelled() => return Ok(cancelled),
        result = tokio::time::timeout(FORM_TIMEOUT, receive) => result,
    };
    let Ok(Ok(mut reply)) = reply else {
        return Ok(cancelled);
    };
    verify(window)?;
    if reply.action == Action::Accept {
        let payload = json!({"chatSessionId":request.chat_session_id,"operation":"redact","value":reply.content});
        let result =
            crate::ai_privacy::ai_privacy(window.clone(), "transform".into(), payload).await;
        if result["ok"] != true || !result["value"].is_object() {
            return Err("AI privacy could not process the CodeBuddy form response".into());
        }
        reply.content = result["value"].clone();
    }
    Ok(reply)
}

pub(super) async fn ask_structured(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
    questions: &Value,
    source: &'static str,
) -> Result<Value, String> {
    let mut form = original("form", questions, &Value::Null)?;
    if form.is_object() {
        form["source"] = json!(source);
    }
    let reply = ask(window, request, output, turn, form, Some(questions)).await?;
    if reply.action == Action::Accept {
        original("answers", questions, &reply.content)
    } else {
        Ok(json!({"outcome":"cancelled"}))
    }
}

fn original(operation: &str, questions: &Value, content: &Value) -> Result<Value, String> {
    if questions.to_string().len() > MAX_FORM_BYTES {
        return Ok(Value::Null);
    }
    let result = || -> rquickjs::Result<String> {
        let runtime = Runtime::new()?;
        runtime.set_memory_limit(8 * 1024 * 1024);
        let context = Context::full(&runtime)?;
        context.with(|ctx| {
            ctx.globals().set("operation", operation)?;
            ctx.globals().set("questionsJson", questions.to_string())?;
            ctx.globals().set("contentJson", content.to_string())?;
            ctx.eval::<(), _>("globalThis.module = { exports: {} };")?;
            ctx.eval::<(), _>(ORIGINAL_QUESTIONS)?;
            ctx.eval(
                r#"(() => {
                const { buildStructuredQuestion, mapGrokQuestionAnswers } = module.exports;
                const questions = JSON.parse(questionsJson);
                return JSON.stringify(operation === "form"
                    ? buildStructuredQuestion(questions, "codebuddy-native")
                    : mapGrokQuestionAnswers(questions, JSON.parse(contentJson), true));
            })()"#,
            )
        })
    }()
    .map_err(|_| "Could not evaluate the original CodeBuddy question format")?;
    serde_json::from_str(&result).map_err(|_| "Invalid CodeBuddy question format".into())
}
