use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::time::{Duration, timeout};

use super::{
    Active, Authority, McpToolEvents, PrivateThread, Request, Turns, combined_prompt, delta, event, privacy,
    private_session, verify,
};
use crate::ai_cli_discovery::{
    Environment,
    copilot_catalog::{self, Rpc},
};
use crate::external_mcp::agent::{AgentMcp, SERVER_NAME};

pub(super) async fn run(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
) -> Result<(), String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|_| "Could not determine the GitHub Copilot environment")?
        .for_catalog(request.agent_env.as_ref(), "copilot");
    let bundled = window
        .path()
        .resource_dir()
        .ok()
        .map(|p| p.join("copilot/copilot.exe"));
    let (binary, script) = copilot_catalog::launch(
        &env,
        request.agent_command.as_deref(),
        bundled.as_deref(),
    )
    .ok_or(
        "Copilot CLI not found. Install with `npm i -g @github/copilot` and run `gh auth login`.",
    )?;
    let cli = script.as_ref().unwrap_or(&binary);
    let protected = private_session(window, &request.chat_session_id).await?;
    let profile = serde_json::to_vec(&(
        env.home(),
        [
            "APPDATA",
            "LOCALAPPDATA",
            "COPILOT_HOME",
            "GH_CONFIG_DIR",
            "COPILOT_GITHUB_TOKEN",
            "GH_TOKEN",
            "GITHUB_TOKEN",
        ]
        .map(|name| env.get(name)),
    ))
    .map_err(super::super::error)?;
    let authority = Authority::Copilot {
        cli: cli.clone(),
        profile: ring::digest::digest(&ring::digest::SHA256, &profile)
            .as_ref()
            .to_vec(),
        protected,
    };
    let state = window.state::<Turns>();
    let previous = request.existing_session_id.as_deref().and_then(|id| {
        super::claude::resume_id("copilot", id, cli, request.agent_command.as_deref())
    });
    let remembered = state
        .1
        .lock()
        .unwrap()
        .get(&request.chat_session_id)
        .map(|thread| (thread.authority == authority, thread.thread.clone()));
    let resume = match remembered {
        Some((true, id)) => Some(id),
        Some((false, _)) => None,
        None if protected && previous.is_some() => {
            return Err(
                "The previous Copilot session cannot be verified for this privacy configuration"
                    .into(),
            );
        }
        None => previous,
    };
    let attachments = request.images.as_deref().unwrap_or_default();
    if protected && !attachments.is_empty() {
        return Err("AI privacy does not support direct agent attachments. Remove the attachment before continuing.".into());
    }
    let attachments = native_attachments(attachments)?;
    let agent_mcp = request.start_mcp(window).await?;
    let mut rpc = Rpc::launch(&env, &binary, script.as_deref())?;
    let (session_id, resumed) = tokio::select! {
        biased;
        _ = turn.interrupt.cancelled() => return Ok(()),
        result = timeout(Duration::from_secs(30), open(&mut rpc, request.model.as_deref(), resume.as_deref(), agent_mcp.as_ref())) => {
            result.map_err(|_| "GitHub Copilot session startup timed out")??
        }
    };
    verify(window)?;
    if private_session(window, &request.chat_session_id).await? != protected {
        return Err("AI privacy settings changed during GitHub Copilot startup".into());
    }
    let prompt = privacy(
        window,
        &request.chat_session_id,
        "redact",
        &combined_prompt(request, !resumed),
    )
    .await?;
    state.1.lock().unwrap().insert(
        request.chat_session_id.clone(),
        PrivateThread {
            thread: session_id.clone(),
            authority,
        },
    );
    event(
        output,
        json!({"type":"session-id","sessionId":session_id,"sdkBackend":"copilot","binPath":cli,"runtime":"sdk"}),
    )?;
    let streamed = timeout(
        Duration::from_secs(60),
        stream(
            window,
            request,
            output,
            &mut rpc,
            &session_id,
            &prompt,
            attachments,
        ),
    );
    let result = tokio::select! {
        biased;
        _ = turn.interrupt.cancelled() => {
            let _ = timeout(Duration::from_secs(1), rpc.request(9, "session.abort", json!({"sessionId":session_id}))).await;
            Ok(())
        }
        result = streamed => result.map_err(|_| "GitHub Copilot did not finish the turn in time")?,
    };
    let _ = timeout(
        Duration::from_secs(2),
        rpc.request(10, "session.destroy", json!({"sessionId":session_id})),
    )
    .await;
    result
}

async fn open(
    rpc: &mut Rpc,
    model: Option<&str>,
    resume: Option<&str>,
    mcp: Option<&AgentMcp>,
) -> Result<(String, bool), String> {
    rpc.connect().await?;
    let mut config = json!({
        "streaming":true, "availableTools":[], "mcpServers":{}, "requestPermission":true,
        "enableConfigDiscovery":false, "enableFileHooks":false, "enableHostGitOperations":false,
        "enableOnDemandInstructionDiscovery":false, "enableSkills":false,
        "continuePendingWork":false, "includeSubAgentStreamingEvents":false,
    });
    if let Some(mcp) = mcp {
        let mut stdio = mcp.stdio();
        stdio["type"] = json!("stdio");
        stdio["tools"] = json!(AgentMcp::tool_names().collect::<Vec<_>>());
        config["mcpServers"][SERVER_NAME] = stdio;
        config["availableTools"] = json!(AgentMcp::tool_names()
            .map(|name| format!("mcp:{SERVER_NAME}-{name}")).collect::<Vec<_>>());
    }
    if let Some(model) = model.filter(|model| !model.is_empty()) {
        config["model"] = json!(model);
    }
    if let Some(resume) = resume {
        let mut options = config.clone();
        options["sessionId"] = json!(resume);
        let reply = rpc.request(3, "session.resume", options).await?;
        if reply["result"]["sessionId"] == resume {
            return Ok((resume.into(), true));
        }
    }
    let reply = rpc.request(4, "session.create", config).await?;
    let id = reply["result"]["sessionId"]
        .as_str()
        .and_then(|id| uuid::Uuid::parse_str(id).ok())
        .ok_or("GitHub Copilot could not open a session. Check CLI login and model settings.")?;
    Ok((id.to_string(), false))
}

async fn stream(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    rpc: &mut Rpc,
    session_id: &str,
    prompt: &str,
    attachments: Vec<Value>,
) -> Result<(), String> {
    rpc.send(
        5,
        "session.send",
        json!({"sessionId":session_id,"prompt":prompt,"attachments":attachments}),
    )
    .await?;
    let mut state = Stream::default();
    let mut tool_events = McpToolEvents::default();
    let mut permission_reply = 100;
    loop {
        let frame = rpc.read_frame().await?;
        verify(window)?;
        if frame.get("id").is_some() && frame.get("method").is_some() {
            return Err("GitHub Copilot requested an unexpected client action".into());
        }
        if frame["id"] == 5 && frame.get("error").is_some() {
            return Err(
                "GitHub Copilot rejected the turn. Check CLI login and model settings.".into(),
            );
        }
        if frame["method"] != "session.event" || frame["params"]["sessionId"] != session_id {
            continue;
        }
        let message = &frame["params"]["event"];
        let data = &message["data"];
        match message["type"].as_str() {
            Some("assistant.reasoning_delta" | "assistant.reasoning") => {
                let streamed = message["type"] == "assistant.reasoning_delta";
                let key = if streamed { "deltaContent" } else { "content" };
                if (streamed || !state.streamed_reasoning)
                    && let Some(text) = data[key].as_str().filter(|text| !text.is_empty())
                {
                    state.reasoning_open = true;
                    state.streamed_reasoning |= streamed;
                    delta(
                        window,
                        request,
                        output,
                        &mut state.reasoning,
                        text,
                        true,
                        false,
                    )
                    .await?;
                    if !streamed {
                        state.close_reasoning(window, request, output).await?;
                    }
                }
            }
            Some("assistant.message_delta") => {
                if let Some(text) = data["deltaContent"]
                    .as_str()
                    .filter(|text| !text.is_empty())
                {
                    state.close_reasoning(window, request, output).await?;
                    state.streamed_text = true;
                    delta(window, request, output, &mut state.text, text, false, false).await?;
                }
            }
            Some("assistant.message") => {
                state.final_text = data["content"].as_str().unwrap_or_default().to_owned();
            }
            Some("tool.execution_start") if request.uses_mcp()
                && data["mcpServerName"] == SERVER_NAME
                && data["mcpToolName"].as_str().is_some_and(AgentMcp::has_tool) =>
            {
                state.close_reasoning(window, request, output).await?;
                let item = json!({"id":data["toolCallId"],"arguments":data["arguments"]});
                let name = data["toolName"].as_str().or_else(|| data["mcpToolName"].as_str()).unwrap_or_default();
                tool_events.emit(window, request, output, &item, name, false).await?;
            }
            Some("tool.execution_complete") if request.uses_mcp() => {
                if let Some(name) = data["toolCallId"].as_str().and_then(|id| tool_events.calls.get(id)).cloned() {
                    let result = &data["result"];
                    let content = if result["content"].is_array() {
                        result["content"].clone()
                    } else {
                        let text = if result.is_null() { String::new() } else {
                            result.as_str().map_or_else(|| result.to_string(), str::to_owned)
                        };
                        json!([{"text":text}])
                    };
                    let item = json!({"id":data["toolCallId"],"error":data["error"],
                        "result":{"content":content,"isError":data["success"] == false}});
                    tool_events.emit(window, request, output, &item, &name, true).await?;
                }
            }
            Some("permission.requested") => {
                if data["resolvedByHook"] == true {
                    continue;
                }
                let id = data["requestId"]
                    .as_str()
                    .ok_or("GitHub Copilot omitted a permission request ID")?;
                let permission = &data["permissionRequest"];
                let approve_once = request.uses_mcp() && permission["kind"] == "mcp"
                    && permission["serverName"] == SERVER_NAME && permission["readOnly"] == true
                    && permission["toolName"].as_str().is_some_and(|name| {
                        AgentMcp::has_tool(name) || name.strip_prefix("netcatty-remote-hosts-")
                            .is_some_and(AgentMcp::has_tool)
                    });
                let decision = if approve_once { "approve-once" } else { "reject" };
                rpc.send(
                    permission_reply,
                    "session.permissions.handlePendingPermissionRequest",
                    json!({
                        "sessionId":session_id,"requestId":id,"result":{"kind":decision},
                    }),
                )
                .await?;
                permission_reply += 1;
            }
            Some("session.error") => return Err(
                "GitHub Copilot could not complete the turn. Check CLI login and model settings."
                    .into(),
            ),
            Some("session.idle") => {
                state.close_reasoning(window, request, output).await?;
                if !state.streamed_text && state.final_text.is_empty() {
                    return Err("Copilot returned an empty response. Run `copilot` once to log in, or `gh auth login`.".into());
                }
                let fallback = if state.streamed_text {
                    ""
                } else {
                    &state.final_text
                };
                return delta(
                    window,
                    request,
                    output,
                    &mut state.text,
                    fallback,
                    false,
                    true,
                )
                .await;
            }
            _ => {}
        }
    }
}

#[derive(Default)]
struct Stream {
    text: String,
    reasoning: String,
    final_text: String,
    streamed_text: bool,
    streamed_reasoning: bool,
    reasoning_open: bool,
}

impl Stream {
    async fn close_reasoning(
        &mut self,
        window: &WebviewWindow,
        request: &Request,
        output: &Channel<Value>,
    ) -> Result<(), String> {
        if self.reasoning_open {
            self.reasoning_open = false;
            delta(window, request, output, &mut self.reasoning, "", true, true).await?;
            event(output, json!({"type":"reasoning-end"}))?;
        }
        Ok(())
    }
}

fn native_attachments(attachments: &[Value]) -> Result<Vec<Value>, String> {
    super::claude::prepare_attachments(attachments)?;
    Ok(attachments.iter().map(|item| json!({
        "type":"blob", "data":item["base64Data"], "mimeType":item["mediaType"], "displayName":item["filename"],
    })).collect())
}
