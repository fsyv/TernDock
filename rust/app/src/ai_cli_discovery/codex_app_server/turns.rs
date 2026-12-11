use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use super::{Connection, Environment, launch};
use crate::{
    app_lock::AppLock,
    external_mcp::agent::{AgentMcp, SERVER_NAME},
};

mod acp;
mod claude;
mod codebuddy;
mod copilot;
mod cursor;
pub(crate) mod forms;
mod providers;

#[derive(Default)]
pub(crate) struct Turns(
    Mutex<HashMap<String, Arc<Active>>>,
    Mutex<HashMap<String, PrivateThread>>,
    Mutex<HashMap<String, Question>>,
    Mutex<HashMap<String, codebuddy::Session>>,
    forms::Forms,
);

struct Question {
    owner: String,
    reviewed: bool,
    reply: oneshot::Sender<Value>,
}

struct QuestionGuard<'a> {
    state: &'a Turns,
    output: &'a Channel<Value>,
    id: String,
    chat: &'a str,
}

impl Drop for QuestionGuard<'_> {
    fn drop(&mut self) {
        self.state.2.lock().unwrap().remove(&self.id);
        let _ = self.output.send(json!({"kind":"interaction-cleared","value":{"interactionIds":[self.id],"chatSessionId":self.chat}}));
    }
}

struct PrivateThread {
    thread: String,
    authority: Authority,
}

#[derive(Clone, PartialEq, Eq)]
enum Authority {
    Codex {
        binary: PathBuf,
        script: Option<PathBuf>,
        credential_home: Option<PathBuf>,
    },
    Claude {
        binary: PathBuf,
        script: Option<PathBuf>,
        working_directory: PathBuf,
        profile: Vec<u8>,
        protected: bool,
    },
    CodeBuddy(codebuddy::Profile),
    Copilot {
        cli: PathBuf,
        profile: Vec<u8>,
        protected: bool,
    },
    Cursor {
        cli: PathBuf,
        workspace: PathBuf,
        profile: Vec<u8>,
        protected: bool,
    },
    Acp {
        backend: acp::Backend,
        cli: PathBuf,
        cwd: PathBuf,
        profile: Vec<u8>,
        protected: bool,
    },
    Provider {
        binary: PathBuf,
        protocol: providers::Protocol,
        profile: Vec<u8>,
        protected: bool,
    },
}

struct Active {
    owner: String,
    chat: String,
    cancel: CancellationToken,
    interrupt: CancellationToken,
    steer: mpsc::Sender<Steer>,
    backend: String,
}

struct Steer {
    prompt: String,
    attachments: Vec<Value>,
    reply: oneshot::Sender<Value>,
}

impl Turns {
    pub(crate) fn cancel(&self, owner: Option<&str>, chat: Option<&str>) {
        for turn in self.0.lock().unwrap().values() {
            if owner.is_none_or(|owner| turn.owner == owner)
                && chat.is_none_or(|chat| turn.chat == chat)
            {
                turn.cancel.cancel();
            }
        }
        self.3.lock().unwrap().retain(|id, session| {
            !(owner.is_none_or(|owner| owner == session.owner())
                && chat.is_none_or(|chat| chat == id))
        });
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Request {
    request_id: String,
    chat_session_id: String,
    sdk_backend: String,
    prompt: String,
    cwd: Option<PathBuf>,
    model: Option<String>,
    existing_session_id: Option<String>,
    agent_command: Option<String>,
    agent_env: Option<HashMap<String, String>>,
    codex_runtime: Option<String>,
    permission_mode: Option<String>,
    tool_integration_mode: Option<String>,
    user_skills_context: Option<String>,
    images: Option<Vec<Value>>,
    history_messages: Option<Vec<Value>>,
    allow_native_user_questions: Option<bool>,
    codebuddy_options: Option<codebuddy::Options>,
}

impl Request {
    fn uses_mcp(&self) -> bool {
        self.tool_integration_mode.as_deref() == Some("mcp")
    }

    async fn start_mcp(&self, window: &WebviewWindow) -> Result<Option<AgentMcp>, String> {
        if self.uses_mcp() {
            AgentMcp::start(window, &self.chat_session_id).await.map(Some)
        } else {
            Ok(None)
        }
    }
}

fn verify(window: &WebviewWindow) -> Result<(), String> {
    if window.label() != "main" && !window.label().starts_with("session-window-") {
        return Err("This window cannot start AI conversations".into());
    }
    window.state::<AppLock>().require_unlocked()
}

#[tauri::command]
pub(crate) async fn sdk_agent_start(
    window: WebviewWindow,
    request: Request,
    output: Channel<Value>,
) -> Result<Value, String> {
    verify(&window)?;
    if !matches!(
        request.sdk_backend.as_str(),
        "agy" | "claude" | "codebuddy" | "copilot" | "cursor" | "grok" | "opencode" | "mimo"
    ) && (request.sdk_backend != "codex"
        || request.codex_runtime.as_deref() != Some("app-server"))
    {
        return Ok(
            json!({"ok":false,"error":"This SDK backend is not available for Windows conversations"}),
        );
    }
    if request.permission_mode.as_deref() == Some("auto") {
        return Ok(
            json!({"ok":false,"error":"This Windows integration requires Observer or Confirm mode"}),
        );
    }
    if !valid_id(&request.request_id)
        || !valid_id(&request.chat_session_id)
        || request.prompt.trim().is_empty()
        || request.prompt.len() > 524_288
    {
        return Err("Invalid SDK turn request".into());
    }
    let (steer, receiver) = mpsc::channel(1);
    let turn = Arc::new(Active {
        owner: window.label().into(),
        chat: request.chat_session_id.clone(),
        cancel: CancellationToken::new(),
        interrupt: CancellationToken::new(),
        steer,
        backend: request.sdk_backend.clone(),
    });
    {
        let registry = window.state::<Turns>();
        let mut turns = registry.0.lock().unwrap();
        if turns.len() >= 8
            || turns.contains_key(&request.request_id)
            || turns
                .values()
                .any(|active| active.chat == request.chat_session_id)
        {
            return Err("An SDK request already exists or the process limit was reached".into());
        }
        turns.insert(request.request_id.clone(), turn.clone());
    }
    tauri::async_runtime::spawn(async move {
        let stream = async {
            match request.sdk_backend.as_str() {
                "claude" => claude::run(&window, &request, &output).await,
                "codebuddy" => codebuddy::run(&window, &request, &output, &turn).await,
                "copilot" => copilot::run(&window, &request, &output, &turn).await,
                "cursor" => cursor::run(&window, &request, &output).await,
                "agy" => acp::run(acp::Backend::Antigravity, &window, &request, &output, &turn).await,
                "grok" => acp::run(acp::Backend::Grok, &window, &request, &output, &turn).await,
                "opencode" | "mimo" => providers::run(&window, &request, &output, &turn).await,
                _ => run_codex(&window, &request, &output, receiver).await,
            }
        };
        let result = tokio::select! {
            biased;
            _ = turn.cancel.cancelled() => Ok(()),
            result = tokio::time::timeout(Duration::from_secs(900), stream) => {
                result.unwrap_or_else(|_| Err("SDK turn timed out".into()))
            }
        };
        window
            .state::<Turns>()
            .0
            .lock()
            .unwrap()
            .remove(&request.request_id);
        let end = match result {
            Ok(()) => json!({"kind":"done"}),
            Err(error) => json!({"kind":"error","error":error}),
        };
        let _ = output.send(end);
    });
    Ok(json!({"ok":true}))
}

#[tauri::command]
pub(crate) async fn sdk_agent_control(
    window: WebviewWindow,
    operation: String,
    request: Value,
) -> Result<Value, String> {
    verify(&window)?;
    let state = window.state::<Turns>();
    if matches!(operation.as_str(), "interaction" | "interactionReview") {
        let id = request["interactionId"]
            .as_str()
            .ok_or("Interaction ID is required")?;
        let mut questions = state.2.lock().unwrap();
        if !questions
            .get(id)
            .is_some_and(|question| question.owner == window.label())
        {
            return Ok(json!({"ok":false,"error":"Interaction not found"}));
        }
        if operation == "interactionReview" {
            let question = questions.get_mut(id).unwrap();
            let first = !question.reviewed;
            question.reviewed = true;
            return Ok(json!({"ok":true,"cancelled":first}));
        }
        let answers = request.get("answers").cloned().unwrap_or_else(|| json!({}));
        if serde_json::to_vec(&answers).map_err(super::error)?.len() > 65_536
            || !answers.is_object()
        {
            return Err("Invalid Codex interaction response".into());
        }
        let question = questions.remove(id).unwrap();
        return Ok(json!({"ok":question.reply.send(answers).is_ok()}));
    }
    let chat = request["chatSessionId"]
        .as_str()
        .filter(|chat| valid_id(chat));
    if operation == "cleanup" {
        if let Some(chat) = chat {
            state.cancel(Some(window.label()), Some(chat));
            state.1.lock().unwrap().remove(chat);
        }
        return Ok(json!({"ok":true}));
    }
    let id = request["requestId"]
        .as_str()
        .ok_or("SDK request ID is required")?;
    let turn = state
        .0
        .lock()
        .unwrap()
        .get(id)
        .filter(|turn| turn.owner == window.label() && chat.is_none_or(|chat| chat == turn.chat))
        .cloned();
    match operation.as_str() {
        "cancel" => {
            if let Some(turn) = turn {
                if matches!(
                    turn.backend.as_str(),
                    "agy" | "codebuddy" | "copilot" | "grok" | "opencode" | "mimo"
                ) {
                    turn.interrupt.cancel();
                } else {
                    turn.cancel.cancel();
                }
            }
            Ok(json!({"ok":true}))
        }
        "steer" => {
            let Some(turn) = turn else {
                return Ok(json!({"status":"inactive"}));
            };
            if turn.backend != "codex" {
                return Ok(json!({"status":"unsupported"}));
            }
            let prompt = request["prompt"]
                .as_str()
                .filter(|prompt| !prompt.trim().is_empty() && prompt.len() <= 524_288)
                .ok_or("Invalid Codex follow-up prompt")?;
            let (reply, receiver) = oneshot::channel();
            turn.steer
                .try_send(Steer {
                    prompt: prompt.into(),
                    attachments: request["images"].as_array().cloned().unwrap_or_default(),
                    reply,
                })
                .map_err(super::error)?;
            Ok(tokio::time::timeout(Duration::from_secs(30), receiver)
                .await
                .ok()
                .and_then(Result::ok)
                .unwrap_or_else(
                    || json!({"status":"failed","message":"Codex follow-up request expired"}),
                ))
        }
        _ => Err("Unknown Codex control operation".into()),
    }
}

async fn run_codex(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    mut steer: mpsc::Receiver<Steer>,
) -> Result<(), String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(super::error)?;
    let child_env = env.for_catalog(request.agent_env.as_ref(), "codex");
    let (binary, script) = launch(&child_env, request.agent_command.as_deref())?;
    let cwd = match request.cwd.clone() {
        Some(path) if path.is_absolute() && path.is_dir() => path,
        Some(_) => return Err("Codex working directory is unavailable".into()),
        None => child_env
            .home()
            .ok_or("Could not determine the Codex working directory")?,
    };
    let version = window.app_handle().package_info().version.to_string();
    let protected = private_session(window, &request.chat_session_id).await?;
    let authority = Authority::Codex {
        credential_home: child_env.config_directory("CODEX_HOME", ".codex"),
        binary: binary.clone(),
        script: script.clone(),
    };
    if protected
        && let Some(existing) = request.existing_session_id.as_deref()
        && !window
            .state::<Turns>()
            .1
            .lock()
            .unwrap()
            .get(&request.chat_session_id)
            .is_some_and(|thread| thread.thread == existing && thread.authority == authority)
    {
        return Err(
            "AI privacy cannot safely resume this agent session. Start a new conversation.".into(),
        );
    }
    let combined = combined_prompt(request, request.existing_session_id.is_none());
    let mut stages = Vec::new();
    let prompt = prepare_input(
        window,
        &request.chat_session_id,
        combined,
        request.images.clone().unwrap_or_default(),
        &mut stages,
    )
    .await?;
    let agent_mcp = request.start_mcp(window).await?;
    let mut server = tokio::time::timeout(
        Duration::from_secs(15),
        Connection::start(&binary, script.as_deref(), &child_env, &version),
    )
    .await
    .map_err(|_| "Codex App Server startup timed out")??;
    let (model, effort) = model_parts(request.model.as_deref());
    let mcp_servers = agent_mcp.as_ref().map_or_else(|| json!({}), |endpoint| {
        let mut config = endpoint.stdio();
        config["default_tools_approval_mode"] = json!("approve");
        json!({(SERVER_NAME):config})
    });
    let mut configuration = json!({"model":model,"cwd":cwd,"approvalPolicy":"never","approvalsReviewer":"user","sandbox":"read-only",
        "config":{"mcp_servers":mcp_servers,"model_reasoning_summary":"concise","features.default_mode_request_user_input":request.allow_native_user_questions == Some(true)}});
    let thread_result = if let Some(id) = request
        .existing_session_id
        .as_deref()
        .filter(|id| valid_id(id))
    {
        configuration["threadId"] = json!(id);
        server.request("thread/resume", configuration).await?
    } else {
        server.request("thread/start", configuration).await?
    };
    let thread_id = thread_result["thread"]["id"]
        .as_str()
        .ok_or("Codex did not return a conversation ID")?;
    if protected {
        window.state::<Turns>().1.lock().unwrap().insert(
            request.chat_session_id.clone(),
            PrivateThread {
                thread: thread_id.into(),
                authority,
            },
        );
    }
    event(output, json!({"type":"session-id","sessionId":thread_id}))?;
    let result = server.request("turn/start", json!({"threadId":thread_id,"input":prompt,"cwd":cwd,"approvalPolicy":"never",
        "approvalsReviewer":"user","sandboxPolicy":{"type":"readOnly","networkAccess":false},"model":model,"effort":effort,"summary":"concise"})).await?;
    let turn_id = result["turn"]["id"]
        .as_str()
        .ok_or("Codex did not return a turn ID")?;
    let mut text = String::new();
    let mut reasoning = String::new();
    let mut has_reasoning = false;
    let mut tool_events = McpToolEvents::default();
    loop {
        let notification = tokio::select! {
            result = server.notification() => result?,
            followup = steer.recv() => {
                let Some(followup) = followup else { break; };
                let outcome = if followup.reply.is_closed() {
                    json!({"status":"failed"})
                } else {
                    match prepare_input(window, &request.chat_session_id, followup.prompt, followup.attachments, &mut stages).await {
                        Ok(prompt) => match tokio::time::timeout(Duration::from_secs(20), server.request("turn/steer", json!({"threadId":thread_id,"expectedTurnId":turn_id,"input":prompt}))).await {
                            Ok(Ok(_)) => json!({"status":"accepted"}),
                            _ => json!({"status":"failed","message":"Codex could not steer the active turn"}),
                        },
                        Err(error) => json!({"status":"failed","message":error}),
                    }
                };
                let _ = followup.reply.send(outcome);
                continue;
            }
        };
        verify(window)?;
        let params = &notification["params"];
        if let Some(rpc_id) = notification.get("id") {
            if notification["method"] == "item/tool/requestUserInput"
                && params["threadId"] == thread_id
                && params["turnId"] == turn_id
                && request.allow_native_user_questions == Some(true)
            {
                let answers = ask(window, request, output, params).await?;
                server
                    .write(json!({"id":rpc_id,"result":{"answers":answers}}))
                    .await?;
            } else {
                server.decline(&notification, rpc_id).await?;
            }
            continue;
        }
        if params["threadId"]
            .as_str()
            .is_some_and(|id| id != thread_id)
            || params["turnId"].as_str().is_some_and(|id| id != turn_id)
        {
            continue;
        }
        match notification["method"].as_str() {
            Some(method @ ("item/started" | "item/completed")) => {
                let item = &params["item"];
                if params["threadId"] == thread_id && params["turnId"] == turn_id
                    && item["type"] == "mcpToolCall"
                    && item["server"] == SERVER_NAME
                    && let Some(name) = item["tool"].as_str()
                    && agent_mcp.is_some() && AgentMcp::has_tool(name)
                {
                    if has_reasoning {
                        delta(window, request, output, &mut reasoning, "", true, true).await?;
                        event(output, json!({"type":"reasoning-end"}))?;
                        has_reasoning = false;
                    }
                    let display_name = format!("{SERVER_NAME}.{name}");
                    tool_events.emit(window, request, output, item, &display_name, method == "item/completed").await?;
                }
            }
            Some("item/agentMessage/delta") => {
                delta(
                    window,
                    request,
                    output,
                    &mut text,
                    params["delta"].as_str().unwrap_or_default(),
                    false,
                    false,
                )
                .await?
            }
            Some("item/reasoning/summaryTextDelta") => {
                has_reasoning = true;
                delta(
                    window,
                    request,
                    output,
                    &mut reasoning,
                    params["delta"].as_str().unwrap_or_default(),
                    true,
                    false,
                )
                .await?;
            }
            Some("turn/plan/updated") => {
                let items: Vec<_> = params["plan"].as_array().into_iter().flatten().map(|item| json!({"text":item["step"],"completed":item["status"] == "completed"})).collect();
                event(
                    output,
                    json!({"type":"plan-update","itemId":format!("codex-plan:{turn_id}"),"items":items,
                    "status":if items.iter().all(|item| item["completed"] == true) { "completed" } else { "running" }}),
                )?;
            }
            Some("thread/tokenUsage/updated") => {
                let last = &params["tokenUsage"]["last"];
                if last.is_object() {
                    event(
                        output,
                        json!({"type":"usage","inputTokens":last["inputTokens"],"cachedInputTokens":last["cachedInputTokens"],
                    "outputTokens":last["outputTokens"],"reasoningTokens":last["reasoningOutputTokens"],"totalTokens":last["totalTokens"]}),
                    )?;
                }
            }
            Some("turn/completed") if params["turn"]["id"] == turn_id => {
                if params["turn"]["status"] == "failed" {
                    return Err("Codex App Server could not complete the turn".into());
                }
                delta(window, request, output, &mut text, "", false, true).await?;
                delta(window, request, output, &mut reasoning, "", true, true).await?;
                if has_reasoning {
                    event(output, json!({"type":"reasoning-end"}))?;
                }
                break;
            }
            _ => {}
        }
    }
    Ok(())
}

#[derive(Default)]
struct McpToolEvents {
    calls: HashMap<String, String>,
    results: HashSet<String>,
}

impl McpToolEvents {
    async fn emit(&mut self, window: &WebviewWindow, request: &Request, output: &Channel<Value>,
        item: &Value, name: &str, completed: bool) -> Result<(), String>
    {
        let Some(id) = item["id"].as_str().filter(|id| valid_id(id)) else { return Ok(()) };
        if self.calls.len() < 4096 && !self.calls.contains_key(id) {
            self.calls.insert(id.into(), name.into());
            let arguments = item["arguments"].as_object().cloned().unwrap_or_default();
            let restored = window.state::<crate::ai_privacy::AiPrivacy>().request("transform".into(),
                json!({"chatSessionId":request.chat_session_id,"operation":"restoreStrict","value":arguments})).await;
            if restored["ok"] != true {
                return Err("AI privacy could not display the tool call".into());
            }
            event(output, json!({"type":"tool-call","toolCallId":id,"toolName":name,"args":restored["value"]}))?;
        }
        if completed && self.calls.contains_key(id) && self.results.insert(id.into()) {
            let error = item["error"]["message"].as_str();
            let result = &item["result"];
            let text = match error {
                Some(message) => message.to_owned(),
                None => {
                    let parts = result["content"].as_array().into_iter().flatten()
                        .filter_map(|part| part.as_str().or_else(|| part["text"].as_str()));
                    let text: String = parts.collect();
                    if text.is_empty() && !result["structuredContent"].is_null() {
                        result["structuredContent"].to_string()
                    } else {
                        text
                    }
                }
            };
            let restored = privacy(window, &request.chat_session_id, "restoreStrict", &text).await?;
            let boundary = restored.floor_char_boundary(1024 * 1024);
            event(output, json!({"type":"tool-result","toolCallId":id,"toolName":name,
                "output":&restored[..boundary],"isError":error.is_some() || result["isError"] == true}))?;
        }
        Ok(())
    }
}

async fn delta(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    pending: &mut String,
    text: &str,
    reasoning: bool,
    flush: bool,
) -> Result<(), String> {
    pending.push_str(text);
    let boundary = pending
        .rfind('[')
        .filter(|start| {
            !flush && {
                let rest = &pending[*start..];
                "[NC_".starts_with(rest) || rest.starts_with("[NC_") && !rest.contains(']')
            }
        })
        .unwrap_or(pending.len());
    if boundary == 0 {
        return Ok(());
    }
    let chunk: String = pending.drain(..boundary).collect();
    let display = privacy(window, &request.chat_session_id, "restoreStrict", &chunk).await?;
    event(
        output,
        if reasoning {
            json!({"type":"reasoning-delta","delta":display})
        } else {
            json!({"type":"text-delta","textDelta":display})
        },
    )
}

async fn ask(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    params: &Value,
) -> Result<Value, String> {
    let Some(questions) = params["questions"]
        .as_array()
        .filter(|questions| !questions.is_empty() && questions.len() <= 16)
    else {
        return Ok(json!({}));
    };
    if serde_json::to_vec(questions).map_err(super::error)?.len() > 65_536 {
        return Ok(json!({}));
    }
    let id = format!("codex_interaction_{}", uuid::Uuid::new_v4());
    let (reply, receive) = oneshot::channel();
    let state = window.state::<Turns>();
    state.2.lock().unwrap().insert(
        id.clone(),
        Question {
            owner: window.label().into(),
            reviewed: false,
            reply,
        },
    );
    let _pending = QuestionGuard {
        state: &state,
        output,
        id: id.clone(),
        chat: &request.chat_session_id,
    };
    let milliseconds = params["autoResolutionMs"]
        .as_u64()
        .unwrap_or(90_000)
        .clamp(1, 300_000);
    output.send(json!({"kind":"interaction-request","value":{"interactionId":id,"source":"codex-app-server","kind":"user-input",
        "requestId":request.request_id,"chatSessionId":request.chat_session_id,"itemId":params["itemId"],"questions":questions,"autoResolutionMs":milliseconds}})).map_err(super::error)?;
    let Ok(Ok(answers)) = tokio::time::timeout(Duration::from_millis(milliseconds), receive).await
    else {
        return Ok(json!({}));
    };
    let mut accepted = serde_json::Map::new();
    for question in questions {
        let Some(key) = question["id"].as_str() else {
            continue;
        };
        let Some(values) = answers[key]["answers"]
            .as_array()
            .filter(|values| values.len() <= 8)
        else {
            continue;
        };
        let mut converted = Vec::new();
        for raw in values {
            let Some(text) = raw.as_str().filter(|text| text.len() <= 8192) else {
                continue;
            };
            let transformed = if question["isSecret"] == true {
                let payload = json!({"chatSessionId":request.chat_session_id,"operation":"redact","value":{"password":text}});
                let result =
                    crate::ai_privacy::ai_privacy(window.clone(), "transform".into(), payload)
                        .await;
                if result["ok"] != true {
                    return Err("AI privacy could not safely process the Codex response".into());
                }
                result["value"]["password"]
                    .as_str()
                    .ok_or("Invalid private answer")?
                    .to_owned()
            } else {
                privacy(window, &request.chat_session_id, "redact", text).await?
            };
            converted.push(transformed);
        }
        accepted.insert(key.into(), json!({"answers":converted}));
    }
    Ok(Value::Object(accepted))
}

async fn private_session(window: &WebviewWindow, session: &str) -> Result<bool, String> {
    let result =
        crate::ai_privacy::ai_privacy(window.clone(), "checkSession".into(), json!(session)).await;
    if result["ok"] == true {
        return Ok(result["enabled"] == true);
    }
    Err("AI privacy settings are unavailable for this conversation".into())
}

fn combined_prompt(request: &Request, replay_history: bool) -> String {
    let mut combined = request
        .user_skills_context
        .as_deref()
        .filter(|text| !text.trim().is_empty())
        .map_or_else(
            || request.prompt.clone(),
            |context| format!("{context}\n\n{}", request.prompt),
        );
    if replay_history
        && let Some(history) = request
            .history_messages
            .as_ref()
            .map(|rows| history_replay(rows))
            .filter(|text| !text.is_empty())
    {
        combined = format!("{history}\n\n{combined}");
    }
    combined
}

fn history_replay(rows: &[Value]) -> String {
    let mut history = String::new();
    for message in rows {
        let role = match message["role"].as_str() {
            Some("assistant") => "ASSISTANT",
            Some("user") => "USER",
            _ => continue,
        };
        let Some(text) = message["content"]
            .as_str()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            continue;
        };
        if history.len() + text.len() > 524_288 {
            break;
        }
        use std::fmt::Write;
        let _ = write!(history, "\n{role}: {text}");
    }
    if history.is_empty() {
        return history;
    }
    format!(
        "[Conversation context replay: the agent SDK may be starting from a fresh local session, so use these prior turns as context and answer only the latest user request.]{history}"
    )
}

async fn prepare_input(
    window: &WebviewWindow,
    session: &str,
    text: String,
    attachments: Vec<Value>,
    stages: &mut Vec<tempfile::TempDir>,
) -> Result<Value, String> {
    if attachments.is_empty() {
        return Ok(
            json!([{"type":"text","text":privacy(window, session, "redact", &text).await?,"text_elements":[]}]),
        );
    }
    if private_session(window, session).await? {
        return Err("AI privacy does not support direct agent attachments. Remove the attachment before continuing.".into());
    }
    if attachments.len() > 8 || stages.len() >= 8 {
        return Err("Too many Codex attachments".into());
    }
    let owner = window.clone();
    let (stage, mut input, paths) =
        tokio::task::spawn_blocking(move || stage_attachments(&owner, attachments))
            .await
            .map_err(super::error)??;
    if private_session(window, session).await? {
        return Err("AI privacy settings changed while staging attachments".into());
    }
    let text = format!(
        "[Attached files: these paths are local to the machine running Netcatty, not remote hosts. Inspect them locally if needed.]\n{paths}\n\n{text}"
    );
    input.insert(0, json!({"type":"text","text":privacy(window,session,"redact",&text).await?,"text_elements":[]}));
    stages.push(stage);
    Ok(json!(input))
}

fn stage_attachments(
    window: &WebviewWindow,
    attachments: Vec<Value>,
) -> Result<(tempfile::TempDir, Vec<Value>, String), String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    let stage = window
        .state::<crate::temp_dirs::TempDirs>()
        .workspace("codex-input")
        .map_err(super::error)?;
    let mut images = Vec::new();
    let mut paths = Vec::new();
    let mut size = 0;
    for (index, attachment) in attachments.into_iter().enumerate() {
        let encoded = attachment["base64Data"]
            .as_str()
            .ok_or("An attachment is missing its file data")?;
        if encoded.len() > 20 * 1024 * 1024 {
            return Err("Codex attachment is too large".into());
        }
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "Codex attachment has invalid encoding")?;
        size += bytes.len();
        if size > 20 * 1024 * 1024 {
            return Err("Codex attachments exceed the combined size limit".into());
        }
        let media = attachment["mediaType"]
            .as_str()
            .unwrap_or_default()
            .to_ascii_lowercase();
        let extension = match media.as_str() {
            "image/png" => "png",
            "image/jpeg" => "jpg",
            "image/webp" => "webp",
            "image/gif" => "gif",
            "text/plain" => "txt",
            _ => "data",
        };
        let path = stage
            .path()
            .join(format!("attachment-{}.{extension}", index + 1));
        std::fs::write(&path, bytes).map_err(super::error)?;
        let name: String = attachment["filename"]
            .as_str()
            .unwrap_or("attachment")
            .chars()
            .filter(|ch| !ch.is_control())
            .take(120)
            .collect();
        if media.starts_with("image/") {
            images.push(json!({"type":"localImage","path":path}));
        }
        paths.push(format!("- {name}: {}", path.display()));
    }
    Ok((stage, images, paths.join("\n")))
}

async fn privacy(
    window: &WebviewWindow,
    session: &str,
    operation: &str,
    value: &str,
) -> Result<String, String> {
    let output = crate::ai_privacy::ai_privacy(
        window.clone(),
        "transform".into(),
        json!({"chatSessionId":session,"operation":operation,"value":value}),
    )
    .await;
    if output["ok"] == true
        && let Some(value) = output["value"].as_str()
    {
        return Ok(value.to_owned());
    }
    Err("AI privacy could not safely process the SDK request".into())
}

fn event(output: &Channel<Value>, event: Value) -> Result<(), String> {
    output
        .send(json!({"kind":"event","event":event}))
        .map_err(super::error)
}

fn valid_id(text: &str) -> bool {
    !text.is_empty() && text.len() <= 256 && !text.chars().any(char::is_control)
}

fn model_parts(model: Option<&str>) -> (Option<&str>, Option<&str>) {
    if let Some((model, effort)) = model.and_then(|model| model.rsplit_once('/'))
        && matches!(
            effort,
            "none" | "minimal" | "low" | "medium" | "high" | "xhigh"
        )
    {
        return (Some(model), Some(effort));
    }
    (model, None)
}
