use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};

use crate::external_mcp::agent::{AgentMcp, SERVER_NAME};
use super::super::{catalog_env_keys, error, resolve_selected};
use super::{
    Active, Authority, Connection, Environment, McpToolEvents, PrivateThread, Request, Turns, combined_prompt,
    delta, event, forms, model_parts, privacy, private_session, valid_id, verify,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Backend {
    Antigravity,
    Grok,
}

impl Backend {
    fn name(self) -> &'static str {
        match self {
            Self::Antigravity => "agy",
            Self::Grok => "grok",
        }
    }

    fn runtime(self) -> &'static str {
        match self {
            Self::Antigravity => "sdk",
            Self::Grok => "acp",
        }
    }

    fn args(self, model: Option<&str>) -> Vec<&str> {
        if self == Self::Antigravity {
            return vec!["acp", "--stdio"];
        }
        let mut args = vec![
            "--no-auto-update",
            "--disallowed-tools",
            "run_terminal_command,run_terminal_cmd,search_replace,write,Agent",
            "agent",
        ];
        let (model, effort) = model
            .and_then(|model| model.strip_suffix("/max").map(|id| (Some(id), Some("max"))))
            .unwrap_or_else(|| model_parts(model));
        if let Some(model) = model {
            args.extend(["-m", model]);
        }
        if let Some(effort) = effort {
            args.extend(["--reasoning-effort", effort]);
        }
        args.push("stdio");
        args
    }
}

fn launch(
    env: &Environment,
    backend: Backend,
    configured: Option<&str>,
) -> Result<(PathBuf, PathBuf, Option<PathBuf>), String> {
    let entry = configured.map(str::trim).map(PathBuf::from).filter(|path| {
        path.is_absolute()
            && path.is_file()
            && path
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    ["js", "cjs", "mjs"]
                        .iter()
                        .any(|suffix| extension.eq_ignore_ascii_case(suffix))
                })
    });
    let cli = entry
        .or_else(|| resolve_selected(env, backend.name(), configured))
        .ok_or("Agent CLI not found")?;
    match cli
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("exe") => Ok((cli.clone(), cli, None)),
        Some("js" | "cjs" | "mjs") => {
            let node = env
                .resolve("node")
                .ok_or("Node.js was not found for the configured ACP entry point")?;
            Ok((cli.clone(), node, Some(cli)))
        }
        _ => Err("ACP requires a native executable or a JavaScript entry point".into()),
    }
}

fn imported_session(value: &str, backend: Backend, cli: &Path) -> Option<String> {
    let value = value.strip_prefix("netcatty-sdk-session:")?;
    if value.len() > 4096 {
        return None;
    }
    let stored: Value = serde_json::from_str(
        &percent_encoding::percent_decode_str(value)
            .decode_utf8()
            .ok()?,
    )
    .ok()?;
    if stored["v"] != 1
        || stored["backend"] != backend.name()
        || stored["runtime"] != backend.runtime()
        || !stored["binPath"]
            .as_str()
            .is_some_and(|path| Path::new(path) == cli)
    {
        return None;
    }
    stored["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .map(str::to_owned)
}

async fn authenticate_grok(
    child: &mut Connection,
    initialize: &Value,
    env: &Environment,
) -> Result<(), String> {
    let Some(methods) = initialize["authMethods"]
        .as_array()
        .filter(|methods| !methods.is_empty())
    else {
        return Ok(());
    };
    let offered = |id: &str| methods.iter().any(|method| method["id"] == id);
    let method = if env.has_value("XAI_API_KEY") && offered("xai.api_key") {
        "xai.api_key"
    } else if offered("cached_token") {
        "cached_token"
    } else if offered("xai.api_key") {
        "xai.api_key"
    } else {
        return Err(
            "Run grok login or configure an XAI API key before starting a conversation".into(),
        );
    };
    child
        .request(
            "authenticate",
            json!({"methodId":method,"_meta":{"headless":true}}),
        )
        .await?;
    Ok(())
}

async fn open_session(
    child: &mut Connection,
    capabilities: &Value,
    cwd: &Path,
    previous: Option<&str>,
    mcp_servers: &Value,
) -> Result<(Value, String, bool), String> {
    if let Some(previous) = previous {
        let session = json!({"sessionId":previous,"cwd":cwd,"mcpServers":mcp_servers});
        let resume = ["sessionCapabilities", "session_capabilities"]
            .iter()
            .any(|key| {
                let flag = &capabilities[key]["resume"];
                !flag.is_null() && flag != false
            });
        if resume && let Ok(reply) = child.request("session/resume", session.clone()).await {
            let id = reply["sessionId"]
                .as_str()
                .filter(|id| valid_id(id))
                .unwrap_or(previous)
                .to_owned();
            return Ok((reply, id, true));
        }
        if (capabilities["loadSession"] == true || capabilities["load_session"] == true)
            && let Ok(reply) = child.request("session/load", session).await
        {
            let id = reply["sessionId"]
                .as_str()
                .filter(|id| valid_id(id))
                .unwrap_or(previous)
                .to_owned();
            return Ok((reply, id, true));
        }
    }
    let reply = child
        .request("session/new", json!({"cwd":cwd,"mcpServers":mcp_servers}))
        .await?;
    let id = reply["sessionId"]
        .as_str()
        .filter(|id| valid_id(id))
        .ok_or("ACP did not return a usable session ID")?
        .to_owned();
    Ok((reply, id, false))
}

async fn prompt_blocks(
    window: &WebviewWindow,
    request: &Request,
    resumed: bool,
) -> Result<Vec<Value>, String> {
    let mut text = combined_prompt(request, !resumed);
    let attachments = request.images.as_deref().unwrap_or_default();
    if attachments.len() > 8
        || (!attachments.is_empty() && private_session(window, &request.chat_session_id).await?)
    {
        return Err("Attachments are unavailable for this ACP conversation".into());
    }
    let mut blocks = Vec::new();
    let mut size = 0;
    for attachment in attachments {
        let media = attachment["mediaType"].as_str().unwrap_or_default();
        let data = attachment["base64Data"]
            .as_str()
            .ok_or("An attachment has no file data")?;
        if data.len() > 16 * 1024 * 1024 {
            return Err("ACP attachment is too large".into());
        }
        let bytes = STANDARD
            .decode(data)
            .map_err(|_| "Invalid ACP attachment encoding")?;
        size += bytes.len();
        if size > 16 * 1024 * 1024 {
            return Err("ACP attachments exceed the combined size limit".into());
        }
        if media.starts_with("image/") {
            blocks.push(json!({"type":"image","data":data,"mimeType":media}));
        } else if media == "text/plain" {
            text.push_str("\n\n");
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    blocks.insert(0, json!({"type":"text","text":privacy(window,&request.chat_session_id,"redact",&text).await?}));
    Ok(blocks)
}

pub(super) async fn run(
    backend: Backend,
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
) -> Result<(), String> {
    if request.permission_mode.as_deref() != Some("observer") {
        return Err("This ACP conversation requires Observer mode".into());
    }
    if backend == Backend::Grok
        && request
            .agent_env
            .as_ref()
            .and_then(|env| env.get("NETCATTY_GROK_RUNTIME"))
            .is_some_and(|runtime| runtime != "acp")
    {
        return Err("This Grok conversation requires ACP mode".into());
    }
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(error)?
        .for_catalog(request.agent_env.as_ref(), backend.name());
    let (cli, binary, script) = launch(&env, backend, request.agent_command.as_deref())?;
    let cwd = request
        .cwd
        .clone()
        .filter(|path| path.is_absolute() && path.is_dir())
        .or_else(|| env.home())
        .ok_or("Working directory is unavailable")?;
    let model = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|model| !model.is_empty());
    if model.is_some_and(|model| model.len() > 512 || model.chars().any(char::is_control)) {
        return Err("Invalid ACP model identifier".into());
    }
    let protected = private_session(window, &request.chat_session_id).await?;
    let profile = serde_json::to_vec(&(
        &binary,
        &script,
        env.home(),
        catalog_env_keys(backend.name())
            .iter()
            .map(|key| env.get(key))
            .collect::<Vec<_>>(),
    ))
    .map_err(error)?;
    let authority = Authority::Acp {
        backend,
        cli: cli.clone(),
        cwd: cwd.clone(),
        profile: digest(&SHA256, &profile).as_ref().to_vec(),
        protected,
    };
    let imported = request
        .existing_session_id
        .as_deref()
        .and_then(|id| imported_session(id, backend, &cli));
    let state = window.state::<Turns>();
    let (remembered, changed_profile) = {
        let threads = state.1.lock().unwrap();
        match threads.get(&request.chat_session_id) {
            Some(thread) if thread.authority == authority => (Some(thread.thread.clone()), false),
            Some(_) => (None, true),
            None => (None, false),
        }
    };
    if protected && imported.is_some() && imported != remembered {
        return Err(
            "AI privacy cannot safely resume this ACP session. Start a new conversation.".into(),
        );
    }
    let previous = remembered.or(imported.filter(|_| !changed_profile));
    let agent_mcp = if backend == Backend::Grok { request.start_mcp(window).await? } else { None };
    let mcp_servers = agent_mcp.as_ref().map_or_else(|| json!([]), |mcp| {
        let mut config = mcp.stdio();
        config["name"] = json!(SERVER_NAME);
        config["type"] = json!("stdio");
        config["env"] = json!([]);
        json!([config])
    });
    let mut child = Connection::spawn_in(
        &binary,
        script.as_deref(),
        &backend.args(model),
        &env,
        true,
        Some(&cwd),
    )?;
    let establish = async {
        let initialize = child.request("initialize", json!({
            "protocolVersion":1,"clientInfo":{"name":"netcatty","version":"1.0.0"},
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false},
        })).await?;
        if backend == Backend::Grok {
            authenticate_grok(&mut child, &initialize, &env).await?;
        }
        let (session, id, resumed) = open_session(
            &mut child,
            &initialize["agentCapabilities"],
            &cwd,
            previous.as_deref(),
            &mcp_servers,
        )
        .await?;
        if backend == Backend::Antigravity
            && let Some(model) = model
            && session["models"]["currentModelId"] != model
        {
            let _ = child
                .request("session/set_model", json!({"sessionId":id,"modelId":model}))
                .await;
        }
        Ok::<_, String>((id, resumed))
    };
    let (id, resumed) = tokio::select! {
        biased;
        _ = turn.interrupt.cancelled() => return Ok(()),
        session = establish => session?,
    };
    let prompt = prompt_blocks(window, request, resumed).await?;
    if private_session(window, &request.chat_session_id).await? != protected {
        return Err("AI privacy settings changed while preparing the ACP request".into());
    }
    verify(window)?;
    if turn.interrupt.is_cancelled() {
        return Ok(());
    }
    state.1.lock().unwrap().insert(
        request.chat_session_id.clone(),
        PrivateThread {
            thread: id.clone(),
            authority,
        },
    );
    event(
        output,
        json!({"type":"session-id","sessionId":id,"sdkBackend":backend.name(),
        "binPath":cli,"runtime":backend.runtime()}),
    )?;
    child.queued.clear();
    let pending = child
        .begin_request("session/prompt", json!({"sessionId":id,"prompt":prompt}))
        .await?;
    let mut text = String::new();
    let mut thinking = String::new();
    let mut reasoning = false;
    let mut questions = HashSet::new();
    let mut tool_events = McpToolEvents::default();
    loop {
        let frame = tokio::select! {
            biased;
            _ = turn.interrupt.cancelled() => {
                let notification = json!({"method":"session/cancel","params":{"sessionId":id}});
                let _ = tokio::time::timeout(Duration::from_millis(500), child.write(notification)).await;
                child.finish().await;
                return Ok(());
            }
            frame = child.next_message() => frame?,
        };
        verify(window)?;
        if let Some(method) = frame["method"].as_str() {
            let params = &frame["params"];
            if let Some(request_id) = frame.get("id").filter(|value| !value.is_null()) {
                if backend == Backend::Grok && method == "_x.ai/ask_user_question" {
                    let result = if params["sessionId"] == id
                        && params["toolCallId"]
                            .as_str()
                            .is_some_and(|id| !id.is_empty() && id.len() <= 512)
                        && questions.len() < 64
                        && questions.insert(request_id.to_string())
                    {
                        forms::ask_structured(
                            window,
                            request,
                            output,
                            turn,
                            &params["questions"],
                            "grok",
                        )
                        .await?
                    } else {
                        json!({"outcome":"cancelled"})
                    };
                    child
                        .write(json!({"id":request_id,"result":result}))
                        .await?;
                } else if matches!(method, "session/request_permission" | "request_permission") {
                    child
                        .write(
                            json!({"id":request_id,"result":{"outcome":{"outcome":"cancelled"}}}),
                        )
                        .await?;
                } else {
                    child.write(json!({"id":request_id,"error":{"code":-32601,"message":"This client operation is unavailable"}})).await?;
                }
                continue;
            }
            if method != "session/update" || params["sessionId"] != id {
                continue;
            }
            let update = &params["update"];
            let fragment = update["content"]["text"]
                .as_str()
                .or_else(|| update["text"].as_str())
                .unwrap_or_default();
            match update["sessionUpdate"]
                .as_str()
                .or_else(|| update["type"].as_str())
            {
                Some(kind @ ("tool_call" | "tool_call_update")) if agent_mcp.is_some() => {
                    let tool_id = update["toolCallId"].as_str().or_else(|| update["tool_call_id"].as_str());
                    let reported = update["toolName"].as_str().or_else(|| update["tool_name"].as_str());
                    let known = tool_id.and_then(|id| tool_events.calls.get(id).map(String::as_str));
                    if let (Some(tool_id), Some(name)) = (tool_id, known.or(reported))
                        && AgentMcp::has_qualified_tool(name)
                    {
                        let name = name.to_owned();
                        let args = update.get("rawInput").or_else(|| update.get("input"));
                        let status = update["status"].as_str().unwrap_or_default();
                        let result = update.get("rawOutput").or_else(|| update.get("content"));
                        let completed = kind == "tool_call_update" && (result.is_some()
                            || matches!(status, "completed" | "failed" | "error" | "cancelled"));
                        let result = result.map(|value| value.as_str().map_or_else(|| value.to_string(), str::to_owned));
                        let item = json!({"id":tool_id,"arguments":args,"error":{"message":update["error"]},
                            "result":{"content":[{"text":result}],"isError":matches!(status,"failed"|"error"|"cancelled")}});
                        if reasoning {
                            delta(window, request, output, &mut thinking, "", true, true).await?;
                            event(output, json!({"type":"reasoning-end"}))?;
                            reasoning = false;
                        }
                        tool_events.emit(window, request, output, &item, &name, completed).await?;
                    }
                }
                Some("agent_thought_chunk" | "thought_chunk" | "thought")
                    if !fragment.is_empty() =>
                {
                    delta(
                        window,
                        request,
                        output,
                        &mut thinking,
                        fragment,
                        true,
                        false,
                    )
                    .await?;
                    reasoning = true;
                }
                Some("agent_message_chunk" | "message_chunk" | "text") if !fragment.is_empty() => {
                    if reasoning {
                        delta(window, request, output, &mut thinking, "", true, true).await?;
                        event(output, json!({"type":"reasoning-end"}))?;
                        reasoning = false;
                    }
                    delta(window, request, output, &mut text, fragment, false, false).await?;
                }
                _ => {}
            }
            continue;
        }
        if frame["id"].as_u64() != Some(pending) {
            continue;
        }
        if reasoning {
            delta(window, request, output, &mut thinking, "", true, true).await?;
            event(output, json!({"type":"reasoning-end"}))?;
        }
        delta(window, request, output, &mut text, "", false, true).await?;
        if !frame["error"].is_null() {
            return Err(
                "ACP could not complete the turn. Check the CLI login and model settings.".into(),
            );
        }
        let usage = &frame["result"]["usage"];
        if !usage.is_null() {
            let count = |camel: &str, snake: &str| {
                usage[camel]
                    .as_u64()
                    .or_else(|| usage[snake].as_u64())
                    .unwrap_or(0)
            };
            event(
                output,
                json!({"type":"usage","inputTokens": count("inputTokens", "input_tokens"),
                "outputTokens":count("outputTokens", "output_tokens")}),
            )?;
        }
        return Ok(());
    }
}
