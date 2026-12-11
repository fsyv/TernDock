use std::{path::Path, time::Duration};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};

use crate::{
    ai_cli_discovery::{claude_catalog, environment::CLAUDE_CATALOG_ENV},
    external_mcp::agent::{AgentMcp, SERVER_NAME},
};

use super::{
    Authority, Connection, Environment, McpToolEvents, PrivateThread, Request, Turns, combined_prompt, delta,
    event, privacy, private_session, verify,
};

const SESSION_PREFIX: &str = "netcatty-sdk-session:";
const STARTUP: Duration = Duration::from_secs(25);
const PROFILE_ERROR: &str =
    "AI privacy cannot safely resume this agent session. Start a new conversation.";

pub(super) async fn run(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
) -> Result<(), String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|_| "Could not determine the Claude Code environment")?
        .for_catalog(request.agent_env.as_ref(), "claude");
    let (binary, script) = claude_catalog::launch(&env, request.agent_command.as_deref())?;
    let cwd = request
        .cwd
        .clone()
        .or_else(|| env.home())
        .filter(|path| path.is_absolute() && path.is_dir())
        .ok_or("Claude Code working directory is unavailable")?;
    let protected = private_session(window, &request.chat_session_id).await?;
    let profile = serde_json::to_vec(&(
        env.home(),
        CLAUDE_CATALOG_ENV
            .iter()
            .map(|name| env.get(name))
            .collect::<Vec<_>>(),
    ))
    .map_err(|_| "Could not identify the Claude Code profile")?;
    let authority = Authority::Claude {
        binary: binary.clone(),
        script: script.clone(),
        working_directory: cwd.clone(),
        profile: ring::digest::digest(&ring::digest::SHA256, &profile)
            .as_ref()
            .to_vec(),
        protected,
    };
    let cli_path = script.as_deref().unwrap_or(&binary);
    let mut previous = request
        .existing_session_id
        .as_deref()
        .and_then(|id| resume_id("claude", id, cli_path, request.agent_command.as_deref()));
    let state = window.state::<Turns>();
    let (remembered, changed_profile) = {
        let threads = state.1.lock().unwrap();
        match threads.get(&request.chat_session_id) {
            Some(thread) if thread.authority == authority => (Some(thread.thread.clone()), false),
            Some(thread) => (None, previous.as_ref() == Some(&thread.thread)),
            None => (None, false),
        }
    };
    if protected && previous.is_some() && previous != remembered {
        return Err(PROFILE_ERROR.into());
    }
    if changed_profile {
        previous = None;
    }
    let resume = remembered.or(previous);
    let history = combined_prompt(request, resume.is_none());
    let attachments = request.images.as_deref().unwrap_or_default();
    if protected && !attachments.is_empty() {
        return Err("AI privacy does not support direct agent attachments. Remove the attachment before continuing.".into());
    }
    let attachments = prepare_attachments(attachments)?;
    let agent_mcp = request.start_mcp(window).await?;
    let mut child = tokio::time::timeout(
        STARTUP,
        start(
            &env,
            &binary,
            script.as_deref(),
            &cwd,
            request.model.as_deref(),
            resume.as_deref(),
            agent_mcp.as_ref(),
        ),
    )
    .await
    .map_err(|_| "Claude Code startup timed out")??;
    verify(window)?;
    if private_session(window, &request.chat_session_id).await? != protected {
        return Err("AI privacy settings changed during Claude Code startup".into());
    }
    let prompt = privacy(window, &request.chat_session_id, "redact", &history).await?;
    send_prompt(&mut child, &prompt, attachments).await?;

    let mut decoder = Decoder { scoped_mcp: agent_mcp.is_some(), ..Decoder::default() };
    let mut tool_events = McpToolEvents::default();
    let mut pending_text = String::new();
    let mut pending_thinking = String::new();
    loop {
        let frame = child.next_message().await.map_err(|_| {
            "Claude Code closed before completing the turn. Check the CLI login and provider settings."
        })?;
        verify(window)?;
        let messages = decoder.decode(&frame)?;
        if agent_mcp.is_some() {
            scoped_tool_events(window, request, output, &mut tool_events, &frame).await?;
        }
        for message in messages {
            match message {
                Message::Session(id) => {
                    window.state::<Turns>().1.lock().unwrap().insert(
                        request.chat_session_id.clone(),
                        PrivateThread {
                            thread: id.clone(),
                            authority: authority.clone(),
                        },
                    );
                    event(
                        output,
                        json!({"type":"session-id","sessionId":id,
                        "sdkBackend":"claude","binPath":cli_path,"runtime":"sdk"}),
                    )?;
                }
                Message::Text(text) => {
                    delta(
                        window,
                        request,
                        output,
                        &mut pending_text,
                        text,
                        false,
                        false,
                    )
                    .await?
                }
                Message::Thinking(text) => {
                    delta(
                        window,
                        request,
                        output,
                        &mut pending_thinking,
                        text,
                        true,
                        false,
                    )
                    .await?
                }
                Message::ReasoningEnd => {
                    delta(
                        window,
                        request,
                        output,
                        &mut pending_thinking,
                        "",
                        true,
                        true,
                    )
                    .await?;
                    event(output, json!({"type":"reasoning-end"}))?;
                }
                Message::Usage(usage) => event(output, usage)?,
                Message::Done => {
                    delta(window, request, output, &mut pending_text, "", false, true).await?;
                    child.finish().await;
                    return Ok(());
                }
            }
        }
    }
}

async fn start(
    env: &Environment,
    binary: &Path,
    script: Option<&Path>,
    cwd: &Path,
    model: Option<&str>,
    resume: Option<&str>,
    mcp: Option<&AgentMcp>,
) -> Result<Connection, String> {
    let args = turn_args(model, resume, mcp)?;
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let mut child = Connection::spawn_in(
        binary,
        script,
        &args,
        &env.claude_catalog_child(),
        false,
        Some(cwd),
    )
    .map_err(|_| "Claude Code could not launch")?;
    claude_catalog::initialize(&mut child).await?;
    Ok(child)
}

fn turn_args(model: Option<&str>, resume: Option<&str>, mcp: Option<&AgentMcp>) -> Result<Vec<String>, String> {
    let settings = mcp.map_or_else(|| claude_catalog::NO_TOOLS_SETTINGS.to_owned(), |_| {
        json!({"disableAllHooks":true,"permissions":{"allow":[format!("mcp__{SERVER_NAME}__*")]}}).to_string()
    });
    let mut args: Vec<_> = claude_catalog::RESTRICTED_ARGS
        .iter()
        .map(|&arg| if arg == claude_catalog::NO_TOOLS_SETTINGS { settings.clone() } else { arg.to_owned() })
        .collect();
    if let Some(mcp) = mcp {
        let mut stdio = mcp.stdio();
        stdio["type"] = json!("stdio");
        args.push("--mcp-config".into());
        args.push(json!({"mcpServers":{(SERVER_NAME):stdio}}).to_string());
    }
    args.push("--include-partial-messages".into());
    if let Some(model) = model.filter(|name| !name.trim().is_empty()) {
        if model.len() > 512 || model.chars().any(char::is_control) {
            return Err("Invalid Claude Code model identifier".into());
        }
        let (name, effort) = match model.rsplit_once('/') {
            Some((name, level))
                if !name.is_empty()
                    && matches!(level, "low" | "medium" | "high" | "xhigh" | "max") =>
            {
                (name, Some(level))
            }
            _ => (model, None),
        };
        args.push(format!("--model={name}"));
        if let Some(effort) = effort {
            args.push(format!("--effort={effort}"));
        }
    }
    if let Some(id) = resume {
        args.push(format!(
            "--resume={}",
            uuid::Uuid::parse_str(id).map_err(|_| "Invalid Claude Code session ID")?
        ));
    }
    Ok(args)
}

async fn scoped_tool_events(window: &WebviewWindow, request: &Request, output: &Channel<Value>,
    events: &mut McpToolEvents, frame: &Value) -> Result<(), String>
{
    for block in frame["message"]["content"].as_array().into_iter().flatten() {
        match (frame["type"].as_str(), block["type"].as_str()) {
            (Some("assistant"), Some("tool_use")) => {
                if let Some(name) = block["name"].as_str().filter(|name| AgentMcp::has_qualified_tool(name)) {
                    let item = json!({"id":block["id"],"arguments":block["input"]});
                    events.emit(window, request, output, &item, name, false).await?;
                }
            }
            (Some("user"), Some("tool_result")) => {
                if let Some(name) = block["tool_use_id"].as_str().and_then(|id| events.calls.get(id)).cloned() {
                    let content = if block["content"].is_string() {
                        json!([{"text":block["content"]}])
                    } else { block["content"].clone() };
                    let item = json!({"id":block["tool_use_id"],"result":{"content":content,"isError":block["is_error"]}});
                    events.emit(window, request, output, &item, &name, true).await?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(super) fn resume_id(
    backend: &str,
    encoded: &str,
    cli_path: &Path,
    configured: Option<&str>,
) -> Option<String> {
    uuid::Uuid::parse_str(&resume_token(backend, encoded, cli_path, configured)?)
        .ok()
        .map(|id| id.to_string())
}

pub(super) fn resume_token(
    backend: &str,
    encoded: &str,
    cli_path: &Path,
    configured: Option<&str>,
) -> Option<String> {
    let encoded = encoded.trim();
    if encoded.len() > 4096 {
        return None;
    }
    if let Some(payload) = encoded.strip_prefix(SESSION_PREFIX) {
        let decoded = percent_encoding::percent_decode_str(payload)
            .decode_utf8()
            .ok()?;
        let identity: Value = serde_json::from_str(&decoded).ok()?;
        return (identity["v"] == 1
            && identity["backend"] == backend
            && identity["runtime"] == "sdk"
            && identity["binPath"]
                .as_str()
                .is_some_and(|path| Path::new(path) == cli_path))
        .then(|| identity["id"].as_str().map(str::to_owned))
        .flatten();
    }
    if configured.is_some_and(|path| path.contains(['/', '\\', ':'])) {
        return None;
    }
    Some(encoded.to_owned())
}

fn session_id(value: &Value) -> Option<String> {
    uuid::Uuid::parse_str(value.as_str()?)
        .ok()
        .map(|id| id.to_string())
}

pub(super) fn prepare_attachments(attachments: &[Value]) -> Result<Vec<Value>, String> {
    if attachments.len() > 8 {
        return Err("Too many Claude Code attachments".into());
    }
    const MAX_BYTES: usize = 20 * 1024 * 1024;
    let mut total = 0;
    attachments
        .iter()
        .map(|image| {
            let media = image["mediaType"]
                .as_str()
                .unwrap_or_default()
                .to_ascii_lowercase();
            let data = image["base64Data"]
                .as_str()
                .filter(|data| !data.is_empty())
                .ok_or("A Claude Code attachment is missing its data")?;
            if data.len() > (MAX_BYTES - total).div_ceil(3) * 4 {
                return Err("Claude Code attachments exceed the combined size limit".into());
            }
            let bytes = STANDARD
                .decode(data)
                .map_err(|_| "A Claude Code attachment has invalid encoding")?;
            total += bytes.len();
            if total > MAX_BYTES {
                return Err("Claude Code attachments exceed the combined size limit".into());
            }
            if matches!(media.as_str(), "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
                return Ok(json!({"type":"image","source":{"type":"base64","media_type":media,"data":data}}));
            }
            if matches!(media.as_str(), "text/plain" | "text/markdown" | "text/csv" | "application/json") {
                let text = std::str::from_utf8(&bytes).map_err(|_| "A Claude Code text attachment has invalid UTF-8")?;
                let name: String = image["filename"].as_str().unwrap_or("attachment")
                    .chars().filter(|ch| !ch.is_control()).take(120).collect();
                return Ok(json!({"type":"text","text":format!("Attached file: {name}\n\n{text}")}));
            }
            Err("Claude Code accepts text, JSON, PNG, JPEG, WebP and GIF attachments in this mode".into())
        })
        .collect()
}

async fn send_prompt(
    child: &mut Connection,
    prompt: &str,
    mut content: Vec<Value>,
) -> Result<(), String> {
    content.insert(0, json!({"type":"text","text":prompt}));
    child
        .write(json!({
            "type":"user","session_id":"","parent_tool_use_id":null,
            "message":{"role":"user","content":content}
        }))
        .await
        .map_err(|_| "Claude Code could not receive the prompt".to_owned())?;
    child.close_input();
    Ok(())
}

#[derive(Debug, PartialEq)]
pub(super) enum Message<'a> {
    Session(String),
    Text(&'a str),
    Thinking(&'a str),
    ReasoningEnd,
    Usage(Value),
    Done,
}

#[derive(Default)]
pub(super) struct Decoder {
    native_questions: bool,
    scoped_mcp: bool,
    session: Option<String>,
    streamed_text: bool,
    streamed_thinking: bool,
    reasoning: Option<u64>,
    content: bool,
    text: bool,
}

impl Decoder {
    pub(super) fn with_native_questions(native_questions: bool) -> Self {
        Self { native_questions, ..Self::default() }
    }

    fn permits_tool(&self, block: &Value) -> bool {
        let name = block["name"].as_str().unwrap_or_default();
        (self.native_questions && name == "AskUserQuestion") || (self.scoped_mcp && AgentMcp::has_qualified_tool(name))
    }

    fn decode<'a>(&mut self, frame: &'a Value) -> Result<Vec<Message<'a>>, String> {
        self.decode_with_fallback(frame, None)
    }

    pub(super) fn decode_with_fallback<'a>(
        &mut self,
        frame: &'a Value,
        fallback: Option<&'a str>,
    ) -> Result<Vec<Message<'a>>, String> {
        let mut messages = Vec::new();
        match frame["type"].as_str() {
            Some("system") if frame["subtype"] == "init" => {
                if let Some(id) =
                    session_id(&frame["session_id"]).filter(|id| self.session.as_ref() != Some(id))
                {
                    self.session = Some(id.clone());
                    messages.push(Message::Session(id));
                }
            }
            Some("stream_event") => {
                let stream = &frame["event"];
                let index = stream["index"].as_u64();
                match stream["type"].as_str() {
                    Some("content_block_start")
                        if stream["content_block"]["type"] == "tool_use"
                            && !self.permits_tool(&stream["content_block"]) =>
                    {
                        return Err(tool_error());
                    }
                    Some("content_block_delta") => match stream["delta"]["type"].as_str() {
                        Some("text_delta") => {
                            if let Some(text) = stream["delta"]["text"]
                                .as_str()
                                .filter(|text| !text.is_empty())
                            {
                                self.streamed_text = true;
                                self.content = true;
                                self.text = true;
                                messages.push(Message::Text(text));
                            }
                        }
                        Some("thinking_delta") => {
                            if let Some(text) = stream["delta"]["thinking"]
                                .as_str()
                                .filter(|text| !text.is_empty())
                            {
                                self.streamed_thinking = true;
                                self.reasoning = index;
                                self.content = true;
                                messages.push(Message::Thinking(text));
                            }
                        }
                        _ => {}
                    },
                    Some("content_block_stop")
                        if self.reasoning.is_some() && self.reasoning == index =>
                    {
                        self.reasoning = None;
                        messages.push(Message::ReasoningEnd);
                    }
                    _ => {}
                }
            }
            Some("assistant") => {
                for block in frame["message"]["content"].as_array().into_iter().flatten() {
                    match block["type"].as_str() {
                        Some("tool_use") if !self.permits_tool(block) => return Err(tool_error()),
                        Some("text") if !self.streamed_text => {
                            if let Some(text) =
                                block["text"].as_str().filter(|text| !text.is_empty())
                            {
                                self.content = true;
                                self.text = true;
                                messages.push(Message::Text(text));
                            }
                        }
                        Some("thinking") if !self.streamed_thinking => {
                            if let Some(text) =
                                block["thinking"].as_str().filter(|text| !text.is_empty())
                            {
                                self.content = true;
                                messages.push(Message::Thinking(text));
                                messages.push(Message::ReasoningEnd);
                            }
                        }
                        _ => {}
                    }
                }
                self.streamed_text = false;
                self.streamed_thinking = false;
            }
            Some("control_request") => return Err(tool_error()),
            Some("result") => {
                if !self.text && let Some(text) = fallback {
                    self.content = true;
                    self.text = true;
                    messages.push(Message::Text(text));
                }
                if frame["is_error"] == true || frame["subtype"] != "success" || !self.content {
                    return Err("Claude Code could not complete the turn. Check the CLI login and provider settings.".into());
                }
                if self.reasoning.take().is_some() {
                    messages.push(Message::ReasoningEnd);
                }
                if let Some(usage) = usage(&frame["usage"]) {
                    messages.push(Message::Usage(usage));
                }
                messages.push(Message::Done);
            }
            _ => {}
        }
        Ok(messages)
    }
}

fn tool_error() -> String {
    "Claude Code requested an action outside this conversation's capabilities".into()
}

fn usage(value: &Value) -> Option<Value> {
    let input = value["input_tokens"].as_u64()?;
    let output = value["output_tokens"].as_u64()?;
    let cached = value["cache_read_input_tokens"].as_u64().unwrap_or(0);
    let created = value["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let input = input.saturating_add(cached).saturating_add(created);
    Some(
        json!({"type":"usage","inputTokens":input,"outputTokens":output,
        "cachedInputTokens":cached,"totalTokens":input.saturating_add(output)}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: &str = "3b0b5ae2-77ca-4376-9f09-83234e73c4e6";

    #[test]
    fn resumes_only_a_matching_claude_sdk_identity() {
        use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
        let executable = Path::new("C:\\Program Files\\Claude\\claude.exe");
        let token = |backend| {
            let json =
                json!({"v":1,"id":SESSION,"backend":backend,"binPath":executable,"runtime":"sdk"});
            format!(
                "{SESSION_PREFIX}{}",
                utf8_percent_encode(&json.to_string(), NON_ALPHANUMERIC)
            )
        };
        assert_eq!(
            resume_id("claude", &token("claude"), executable, Some("claude")),
            Some(SESSION.into())
        );
        assert!(resume_id("claude", &token("codex"), executable, None).is_none());
        assert!(resume_id("claude", &token("claude"), Path::new("another.exe"), None).is_none());
        assert!(resume_id("claude", SESSION, executable, Some("C:\\Other\\claude.exe")).is_none());
        assert_eq!(resume_id("claude", SESSION, executable, None), Some(SESSION.into()));
    }

    #[test]
    fn translates_partial_messages_once_and_rejects_unexpected_tool_requests() {
        let mut decoder = Decoder::default();
        let frames = [
            json!({"type":"system","subtype":"init","session_id":SESSION}),
            json!({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Reasoning"}}}),
            json!({"type":"stream_event","event":{"type":"content_block_stop","index":0}}),
            json!({"type":"stream_event","event":{"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Answer"}}}),
            json!({"type":"assistant","message":{"content":[{"type":"thinking","thinking":"Reasoning"},{"type":"text","text":"Answer"}]}}),
            json!({"type":"result","subtype":"success","usage":{"input_tokens":8,"output_tokens":5,"cache_read_input_tokens":2}}),
        ];
        let mut events = Vec::new();
        for frame in &frames {
            events.extend(decoder.decode(frame).unwrap());
        }
        assert_eq!(
            events,
            [
                Message::Session(SESSION.into()),
                Message::Thinking("Reasoning"),
                Message::ReasoningEnd,
                Message::Text("Answer"),
                Message::Usage(
                    json!({"type":"usage","inputTokens":10,"outputTokens":5,"cachedInputTokens":2,"totalTokens":15})
                ),
                Message::Done,
            ]
        );
        assert!(
            decoder
                .decode(&json!({"type":"control_request","request":{"subtype":"can_use_tool"}}))
                .is_err()
        );
        assert!(
            decoder
                .decode(&json!({"type":"assistant","message":{"content":[{"type":"tool_use"}]}}))
                .is_err()
        );
    }

    #[test]
    fn passes_supported_attachments_as_contents() {
        let attachments = prepare_attachments(&[
            json!({"filename":"Notes.txt","mediaType":"text/plain","base64Data":"5L2g5aW9"}),
            json!({"filename":"Picture.png","mediaType":"IMAGE/PNG","base64Data":"AAECAw=="}),
        ])
        .unwrap();
        assert_eq!(attachments[0]["text"], "Attached file: Notes.txt\n\n你好");
        assert_eq!(attachments[1]["source"]["media_type"], "image/png");
        assert!(prepare_attachments(&[
            json!({"filename":"Archive.zip","mediaType":"application/zip","base64Data":"AAECAw=="}),
        ]).is_err());
    }

    #[tokio::test]
    #[ignore = "requires the loopback provider from check-windows-claude-chat.mjs"]
    async fn real_claude_streams_and_resumes_with_loopback_provider() {
        let env = Environment::read();
        let path = std::env::var("NETCATTY_TEST_CLAUDE_BINARY").unwrap();
        let cwd = env.home().unwrap();
        let (binary, script) = claude_catalog::launch(&env, Some(&path)).unwrap();
        let mut resume = None;
        for turn in 1..=2 {
            let run = async {
                let mut child = start(
                    &env,
                    &binary,
                    script.as_deref(),
                    &cwd,
                    Some("sonnet/medium"),
                    resume.as_deref(),
                    None,
                )
                .await
                .unwrap();
                send_prompt(&mut child, &format!("Fixture turn {turn}"), Vec::new())
                    .await
                    .unwrap();
                let mut decoder = Decoder::default();
                let mut text = String::new();
                loop {
                    let frame = child.next_message().await.unwrap();
                    for event in decoder.decode(&frame).unwrap() {
                        match event {
                            Message::Text(fragment) => text.push_str(fragment),
                            Message::Done => {
                                child.finish().await;
                                return (text, decoder.session.unwrap());
                            }
                            _ => {}
                        }
                    }
                }
            };
            let (text, id) = tokio::time::timeout(Duration::from_secs(25), run)
                .await
                .unwrap();
            assert_eq!(text, format!("Fixture answer {turn}."));
            if let Some(last) = resume.replace(id) {
                assert_eq!(&last, resume.as_ref().unwrap());
            }
        }
        let cancel = async {
            let mut child = start(
                &env,
                &binary,
                script.as_deref(),
                &cwd,
                Some("sonnet/medium"),
                resume.as_deref(),
                None,
            )
            .await
            .unwrap();
            send_prompt(&mut child, "Fixture cancel", Vec::new())
                .await
                .unwrap();
            let mut decoder = Decoder::default();
            loop {
                let frame = child.next_message().await.unwrap();
                if decoder
                    .decode(&frame)
                    .unwrap()
                    .iter()
                    .any(|event| matches!(event, Message::Text(_)))
                {
                    return;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(25), cancel)
            .await
            .unwrap();
    }
}
