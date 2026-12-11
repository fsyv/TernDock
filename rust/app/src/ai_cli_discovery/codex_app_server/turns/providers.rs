use std::{
    collections::{HashMap, HashSet},
    path::Path,
};

use reqwest::Method;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::time::{Duration, timeout};

use super::{
    Active, Authority, McpToolEvents, PrivateThread, Request, Turns, combined_prompt, delta, event, forms,
    privacy, private_session, stage_attachments, verify,
};
use crate::ai_cli_discovery::{
    Environment, mimo_catalog, opencode_catalog,
    provider_server::{self, Options, Server},
};
use crate::external_mcp::agent::{AgentMcp, SERVER_NAME};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Protocol {
    OpenCodeV1,
    OpenCodeV2,
    MiMo,
}

impl Protocol {
    fn v2(self) -> bool {
        self == Self::OpenCodeV2
    }

    fn prefix(self) -> &'static str {
        if self == Self::MiMo {
            "MIMOCODE"
        } else {
            "OPENCODE"
        }
    }

    fn session_route(self) -> &'static str {
        if self.v2() {
            "/api/session"
        } else {
            "/session"
        }
    }

    fn config(self, env: &Environment, ask_questions: bool) -> Value {
        let caller = env
            .get(&format!("{}_CONFIG_CONTENT", self.prefix()))
            .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
        let mut config = if self.v2() {
            json!({"share":"disabled","update":"disable","permissions":deny_rules()})
        } else {
            json!({"share":"disabled","autoupdate":false,"permission":{"*":"deny"},"mcp":{}})
        };
        if ask_questions {
            config["permission"]["question"] = json!("allow");
        }
        if let Some(caller) = caller {
            let allowed: &[&str] = if self.v2() {
                &["providers", "model"]
            } else {
                &[
                    "provider",
                    "model",
                    "disabled_providers",
                    "enabled_providers",
                ]
            };
            for &key in allowed {
                if let Some(value) = caller.get(key) {
                    config[key] = value.clone();
                }
            }
        }
        config
    }
}

pub(super) async fn run(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
) -> Result<(), String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|_| "Could not determine the AI CLI environment")?
        .for_catalog(request.agent_env.as_ref(), &request.sdk_backend);
    let mimo = request.sdk_backend == "mimo";
    let command = request.agent_command.as_deref();
    let binary = if mimo {
        mimo_catalog::binary(&env, command)
    } else {
        opencode_catalog::binary(&env, command)
    }
    .ok_or("The selected AI CLI executable is unavailable")?;
    let protocol = if mimo {
        Protocol::MiMo
    } else if opencode_catalog::is_v2(&env, &binary).await {
        Protocol::OpenCodeV2
    } else {
        Protocol::OpenCodeV1
    };
    let directory = request
        .cwd
        .as_deref()
        .filter(|path| path.is_absolute() && path.is_dir());
    let protected = private_session(window, &request.chat_session_id).await?;
    let ask_questions =
        protocol == Protocol::OpenCodeV1 && request.allow_native_user_questions == Some(true);
    let mut config = protocol.config(&env, ask_questions);
    let uses_mcp = protocol == Protocol::OpenCodeV1 && request.uses_mcp();
    let profile = serde_json::to_vec(&(
        env.home(),
        directory,
        &config,
        uses_mcp,
        [
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
            "OPENCODE_CONFIG",
            "OPENCODE_CONFIG_DIR",
            "MIMOCODE_CONFIG",
            "MIMOCODE_CONFIG_DIR",
        ]
        .map(|name| env.get(name)),
    ))
    .map_err(super::super::error)?;
    let authority = Authority::Provider {
        binary: binary.clone(),
        protocol,
        profile: ring::digest::digest(&ring::digest::SHA256, &profile)
            .as_ref()
            .to_vec(),
        protected,
    };
    let state = window.state::<Turns>();
    let token = request
        .existing_session_id
        .as_deref()
        .and_then(|id| super::claude::resume_token(&request.sdk_backend, id, &binary, command))
        .filter(|id| path_token(id));
    let recorded = state
        .1
        .lock()
        .unwrap()
        .get(&request.chat_session_id)
        .map(|thread| (thread.authority == authority, thread.thread.clone()));
    let resume = match recorded {
        Some((true, id)) => Some(id),
        Some((false, _)) => None,
        None if protected && token.is_some() => {
            return Err(
                "The prior AI CLI session cannot be verified for this privacy configuration".into(),
            );
        }
        None => token,
    };
    let attachments = request.images.as_deref().unwrap_or_default();
    if protected && !attachments.is_empty() {
        return Err("AI privacy does not support direct agent attachments. Remove the attachment before continuing.".into());
    }
    if attachments.len() > 8 {
        return Err("Too many AI CLI attachments".into());
    }
    let agent_mcp = if uses_mcp { request.start_mcp(window).await? } else { None };
    if let Some(mcp) = &agent_mcp {
        config["mcp"][SERVER_NAME] = json!({"type":"local","command":mcp.local_command(),
            "environment":{},"enabled":true});
        config["permission"][format!("{SERVER_NAME}_*")] = json!("allow");
    }
    let config = config.to_string();
    let options = Options {
        prefix: protocol.prefix(),
        user: if mimo { "netcatty" } else { "opencode" },
        config: &config,
        startup: Duration::from_secs(if mimo { 15 } else { 60 }),
        reports_password: protocol.v2(),
        conversation: true,
    };
    let session = Conversation {
        window,
        request,
        output,
        turn,
        protocol,
        directory,
        protected,
        ask_questions,
        uses_mcp,
    };
    let launch = provider_server::with_server(&env, &binary, options, |server| {
        session.run(server, resume, authority, &binary)
    });
    tokio::pin!(launch);
    // Let the command send a bounded interrupt once a session has been started.
    // A stop during CLI startup still drops the process and its job promptly.
    tokio::select! {
        biased;
        result = &mut launch => result,
        _ = turn.interrupt.cancelled() => {
            timeout(Duration::from_secs(3), &mut launch).await.unwrap_or(Ok(()))
        }
    }
}

struct Conversation<'a> {
    window: &'a WebviewWindow,
    request: &'a Request,
    output: &'a Channel<Value>,
    turn: &'a Active,
    protocol: Protocol,
    directory: Option<&'a Path>,
    protected: bool,
    ask_questions: bool,
    uses_mcp: bool,
}

impl Conversation<'_> {
    async fn run(
        self,
        server: Server,
        resume: Option<String>,
        authority: Authority,
        binary: &Path,
    ) -> Result<(), String> {
        let (session, resumed) = self.open(&server, resume).await?;
        verify(self.window)?;
        if private_session(self.window, &self.request.chat_session_id).await? != self.protected {
            return Err("AI privacy settings changed during AI CLI startup".into());
        }
        let (body, _attachments) = self.prompt_body(resumed).await?;
        self.window.state::<Turns>().1.lock().unwrap().insert(
            self.request.chat_session_id.clone(),
            PrivateThread {
                thread: session.clone(),
                authority,
            },
        );
        event(
            self.output,
            json!({"type":"session-id","sessionId":session,
            "sdkBackend":self.request.sdk_backend,"binPath":binary,"runtime":"sdk"}),
        )?;
        let outcome = tokio::select! {
            biased;
            _ = self.turn.interrupt.cancelled() => None,
            result = self.stream(&server, &session, &body) => Some(result),
        };
        if let Some(Ok(())) = outcome {
            return Ok(());
        }
        let method = if self.protocol.v2() {
            "interrupt"
        } else {
            "abort"
        };
        let path = format!("{}/{session}/{method}", self.protocol.session_route());
        let _ = timeout(
            Duration::from_secs(2),
            server.send(
                Method::POST,
                &path,
                "application/json",
                self.legacy_directory(),
                None,
            ),
        )
        .await;
        outcome.unwrap_or(Ok(()))
    }

    fn legacy_directory(&self) -> Option<&Path> {
        if self.protocol.v2() {
            None
        } else {
            self.directory
        }
    }

    async fn open(
        &self,
        server: &Server,
        resume: Option<String>,
    ) -> Result<(String, bool), String> {
        let root = self.protocol.session_route();
        let model = self.request.model.as_deref().and_then(model_parts);
        if let Some(id) = resume {
            let route = format!("{root}/{id}");
            let response = if self.protocol.v2()
                && let Some((provider, model)) = model
            {
                send(
                    server,
                    Method::POST,
                    &format!("{route}/model"),
                    None,
                    Some(&json!({
                        "model":{"providerID":provider,"id":model},
                    })),
                )
                .await?
            } else {
                send(server, Method::GET, &route, self.legacy_directory(), None).await?
            };
            if response.status().is_success() {
                return Ok((id, true));
            }
            if response.status() != reqwest::StatusCode::NOT_FOUND {
                return Err("The AI CLI could not restore the previous session".into());
            }
        }
        let title = if self.protocol == Protocol::MiMo {
            "Netcatty MiMo Code"
        } else {
            "Netcatty OpenCode"
        };
        let mut body = json!({"title":title});
        if self.protocol.v2() {
            body["permissions"] = deny_rules();
            if let Some(directory) = self.directory {
                body["location"] = json!({"directory":directory});
            }
            if let Some((provider, model)) = model {
                body["model"] = json!({"providerID":provider,"id":model});
            }
        }
        let response = send(
            server,
            Method::POST,
            root,
            self.legacy_directory(),
            Some(&body),
        )
        .await?;
        let payload = provider_server::read_json(checked(response)?).await?;
        let data = payload.get("data").unwrap_or(&payload);
        let id = data["id"]
            .as_str()
            .filter(|value| path_token(value))
            .ok_or("The AI CLI did not create a session")?;
        Ok((id.to_owned(), false))
    }

    async fn prompt_body(
        &self,
        resumed: bool,
    ) -> Result<(Value, Option<tempfile::TempDir>), String> {
        let mut paths = Vec::new();
        let mut stage = None;
        let mut prompt = combined_prompt(self.request, !resumed);
        if let Some(attachments) = &self.request.images
            && !attachments.is_empty()
        {
            let images: Vec<_> = attachments
                .iter()
                .filter(|file| image_mime(file).is_some())
                .cloned()
                .collect();
            for item in super::claude::prepare_attachments(attachments)? {
                if let Some(text) = item["text"].as_str() {
                    prompt.push_str("\n\n");
                    prompt.push_str(text);
                }
            }
            if !images.is_empty() {
                let owner = self.window.clone();
                let files = images.clone();
                let (directory, local, _) =
                    tokio::task::spawn_blocking(move || stage_attachments(&owner, files))
                        .await
                        .map_err(super::super::error)??;
                for (file, path) in images.iter().zip(local) {
                    let path = path["path"]
                        .as_str()
                        .ok_or("An attachment has an invalid path")?;
                    let uri = url::Url::from_file_path(path)
                        .map_err(|_| "An attachment has an invalid path")?;
                    let name: String = file["filename"]
                        .as_str()
                        .unwrap_or("attachment")
                        .chars()
                        .filter(|ch| !ch.is_control())
                        .take(120)
                        .collect();
                    paths.push((uri.to_string(), name, image_mime(file).unwrap().to_owned()));
                }
                stage = Some(directory);
            }
        }
        if private_session(self.window, &self.request.chat_session_id).await? != self.protected {
            return Err("AI privacy settings changed while preparing the AI CLI prompt".into());
        }
        let prompt = privacy(
            self.window,
            &self.request.chat_session_id,
            "redact",
            &prompt,
        )
        .await?;
        let body = if self.protocol.v2() {
            let mut body = json!({"text":prompt});
            if !paths.is_empty() {
                body["files"] = json!(
                    paths
                        .iter()
                        .map(|(uri, name, _)| json!({"uri":uri,"name":name}))
                        .collect::<Vec<_>>()
                );
            }
            body
        } else {
            let mut parts = vec![json!({"type":"text","text":prompt})];
            parts.extend(paths.iter().map(
                |(uri, name, mime)| json!({"type":"file","url":uri,"filename":name,"mime":mime}),
            ));
            let mut body = json!({"parts":parts});
            if let Some((provider, model)) = self.request.model.as_deref().and_then(model_parts) {
                body["model"] = json!({"providerID":provider,"modelID":model});
            }
            body
        };
        Ok((body, stage))
    }

    async fn stream(&self, server: &Server, session: &str, body: &Value) -> Result<(), String> {
        let path = if self.protocol.v2() {
            "/api/event"
        } else {
            "/global/event"
        };
        let response = timeout(
            Duration::from_secs(15),
            server.get(path, "text/event-stream"),
        )
        .await
        .map_err(|_| "AI CLI event subscription timed out")?
        .map_err(|_| "Could not subscribe to AI CLI events")?;
        if !response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/event-stream"))
        {
            return Err("The AI CLI did not return an event stream".into());
        }
        let endpoint = if self.protocol.v2() {
            "prompt"
        } else {
            "prompt_async"
        };
        let path = format!("{}/{session}/{endpoint}", self.protocol.session_route());
        let mut events = Events::new(response);
        if self.protocol == Protocol::MiMo
            && timeout(Duration::from_secs(15), events.next())
                .await
                .map_err(|_| "MiMo Code did not acknowledge the event subscription")??
                .is_none()
        {
            return Err("MiMo Code closed the event subscription during startup".into());
        }
        let posted = server.send(
            Method::POST,
            &path,
            "application/json",
            self.legacy_directory(),
            Some(body),
        );
        let streamed = self.consume(server, session, events);
        tokio::try_join!(
            async {
                checked(
                    posted
                        .await
                        .map_err(|_| "Could not send the AI CLI prompt")?,
                )?;
                Ok(())
            },
            streamed
        )?;
        Ok(())
    }

    async fn consume(
        &self,
        server: &Server,
        session: &str,
        mut events: Events,
    ) -> Result<(), String> {
        let mut text = Output::default();
        let mut tool_events = McpToolEvents::default();
        let mut answered_questions = HashSet::new();
        while let Some(frame) = events.next().await? {
            verify(self.window)?;
            if self.uses_mcp {
                let event = frame.get("payload").unwrap_or(&frame);
                let part = &event["properties"]["part"];
                let state = &part["state"];
                if event["type"] == "message.part.updated" && part["type"] == "tool"
                    && part["sessionID"] == session && matches!(state["status"].as_str(), Some("running" | "completed" | "error"))
                    && let Some(name) = part["tool"].as_str()
                    && name.strip_prefix("netcatty-remote-hosts_").is_some_and(AgentMcp::has_tool)
                {
                    text.end_reasoning(self).await?;
                    let item = json!({"id":part["callID"],"arguments":state["input"],
                        "error":{"message":state["error"]},"result":{"content":[{"text":state["output"]}]}});
                    tool_events.emit(self.window, self.request, self.output, &item, name,
                        state["status"] != "running").await?;
                }
            }
            if self.ask_questions {
                let event = frame.get("payload").unwrap_or(&frame);
                let request = &event["properties"];
                if event["type"] == "question.asked"
                    && request["sessionID"] == session
                    && let Some(id) = request["id"].as_str().filter(|id| path_token(id))
                {
                    if answered_questions.len() >= 64 {
                        return Err("Too many OpenCode questions in one turn".into());
                    }
                    if answered_questions.insert(id.to_owned()) {
                        self.answer_question(server, id, &request["questions"])
                            .await?;
                    }
                    continue;
                }
            }
            let update = text.decode(self.protocol, &frame, session);
            match update {
                Update::Text(value) => {
                    text.started = true;
                    text.has_content = true;
                    text.end_reasoning(self).await?;
                    delta(
                        self.window,
                        self.request,
                        self.output,
                        &mut text.text,
                        &value,
                        false,
                        false,
                    )
                    .await?;
                }
                Update::Reasoning(value) => {
                    text.started = true;
                    text.has_content = true;
                    text.reasoning_open = true;
                    delta(
                        self.window,
                        self.request,
                        self.output,
                        &mut text.reasoning,
                        &value,
                        true,
                        false,
                    )
                    .await?;
                }
                Update::Started => text.started = true,
                Update::EndReasoning => text.end_reasoning(self).await?,
                Update::Idle if text.started => {
                    if !text.has_content {
                        return Err("The AI CLI completed the turn without a reply".into());
                    }
                    text.end_reasoning(self).await?;
                    return delta(
                        self.window,
                        self.request,
                        self.output,
                        &mut text.text,
                        "",
                        false,
                        true,
                    )
                    .await;
                }
                Update::Error => {
                    return Err("The AI CLI reported a failed conversation turn".into());
                }
                Update::Permission { id, legacy } => {
                    if self.protocol.v2() || !path_token(&id) {
                        return Err("The AI CLI requested an unexpected permission".into());
                    }
                    let (route, body) = if legacy {
                        (
                            format!("/session/{session}/permissions/{id}"),
                            json!({"response":"reject"}),
                        )
                    } else {
                        (format!("/permission/{id}/reply"), json!({"reply":"reject"}))
                    };
                    checked(
                        send(
                            server,
                            Method::POST,
                            &route,
                            self.legacy_directory(),
                            Some(&body),
                        )
                        .await?,
                    )?;
                }
                Update::Idle | Update::Ignore => {}
            }
        }
        Err("The AI CLI closed the event stream before the turn completed".into())
    }

    async fn answer_question(
        &self,
        server: &Server,
        id: &str,
        questions: &Value,
    ) -> Result<(), String> {
        let questions = questions.as_array().into_iter().flatten().take(9).map(|question| {
            json!({"question":question["question"],"options":question["options"],"multiSelect":question["multiple"] == true})
        }).collect::<Vec<_>>();
        let result = forms::ask_structured(
            self.window,
            self.request,
            self.output,
            self.turn,
            &json!(questions),
            "opencode-native",
        )
        .await?;
        if self.turn.interrupt.is_cancelled() {
            return Ok(());
        }
        let (action, body) = if result["outcome"] == "accepted" {
            let answers = questions
                .iter()
                .map(|question| {
                    let name = question["question"].as_str().unwrap_or_default();
                    if let Some(notes) = result["annotations"][name]["notes"].as_str() {
                        json!([notes])
                    } else {
                        result["answers"][name].clone()
                    }
                })
                .collect::<Vec<_>>();
            ("reply", Some(json!({"answers":answers})))
        } else {
            ("reject", None)
        };
        let route = format!("/question/{id}/{action}");
        let response = timeout(
            Duration::from_secs(8),
            send(
                server,
                Method::POST,
                &route,
                self.legacy_directory(),
                body.as_ref(),
            ),
        )
        .await
        .map_err(|_| "OpenCode question response timed out")??;
        let accepted = checked(response)?
            .json::<bool>()
            .await
            .map_err(super::super::error)?;
        if accepted {
            Ok(())
        } else {
            Err("OpenCode did not accept the question response".into())
        }
    }
}

fn image_mime(file: &Value) -> Option<&str> {
    let mime = file["mediaType"].as_str()?;
    matches!(
        mime,
        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
    )
    .then_some(mime)
}

fn deny_rules() -> Value {
    json!([{"action":"*","resource":"*","effect":"deny"}])
}

fn path_token(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn model_parts(model: &str) -> Option<(&str, &str)> {
    model
        .trim()
        .split_once('/')
        .filter(|(provider, model)| !provider.is_empty() && !model.is_empty())
}

async fn send(
    server: &Server,
    method: Method,
    path: &str,
    directory: Option<&Path>,
    body: Option<&Value>,
) -> Result<reqwest::Response, String> {
    timeout(
        Duration::from_secs(20),
        server.send(method, path, "application/json", directory, body),
    )
    .await
    .map_err(|_| "The AI CLI did not acknowledge the request")?
    .map_err(|_| "Could not connect to the AI CLI".into())
}

fn checked(response: reqwest::Response) -> Result<reqwest::Response, String> {
    response.error_for_status().map_err(|error| {
        error.status().map_or_else(
            || "The AI CLI request failed".into(),
            |status| format!("The AI CLI rejected the request ({status})"),
        )
    })
}

struct Events {
    response: reqwest::Response,
    chunk: Vec<u8>,
    scan: usize,
    data: Vec<u8>,
}

impl Events {
    fn new(response: reqwest::Response) -> Self {
        Self {
            response,
            chunk: Vec::new(),
            scan: 0,
            data: Vec::new(),
        }
    }

    async fn next(&mut self) -> Result<Option<Value>, String> {
        const LIMIT: usize = 1024 * 1024;
        loop {
            if let Some(newline) = self.chunk[self.scan..]
                .iter()
                .position(|byte| *byte == b'\n')
            {
                let end = self.scan + newline;
                let line = &self.chunk[self.scan..end];
                let line = line.strip_suffix(b"\r").unwrap_or(line);
                self.scan = end + 1;
                if line.is_empty() && !self.data.is_empty() {
                    let frame = serde_json::from_slice(&self.data)
                        .map_err(|_| "The AI CLI sent an invalid event");
                    self.data.clear();
                    return frame.map(Some).map_err(str::to_owned);
                }
                if let Some(data) = line.strip_prefix(b"data:") {
                    let data = data.strip_prefix(b" ").unwrap_or(data);
                    if self.data.len().saturating_add(data.len()) >= LIMIT {
                        return Err("The AI CLI sent an oversized event".into());
                    }
                    if !self.data.is_empty() {
                        self.data.push(b'\n');
                    }
                    self.data.extend_from_slice(data);
                }
                continue;
            }
            self.chunk.drain(..self.scan);
            self.scan = 0;
            let Some(bytes) = self
                .response
                .chunk()
                .await
                .map_err(|_| "The AI CLI event stream failed")?
            else {
                return Ok(None);
            };
            if self.chunk.len().saturating_add(bytes.len()) > LIMIT {
                return Err("The AI CLI sent an oversized event line".into());
            }
            self.chunk.extend_from_slice(&bytes);
        }
    }
}

#[derive(Default)]
struct Output {
    started: bool,
    has_content: bool,
    text: String,
    reasoning: String,
    reasoning_open: bool,
    messages: HashMap<String, String>,
    parts: HashMap<String, (bool, usize)>,
}

enum Update {
    Text(String),
    Reasoning(String),
    EndReasoning,
    Started,
    Idle,
    Error,
    Permission { id: String, legacy: bool },
    Ignore,
}

impl Output {
    async fn end_reasoning(&mut self, conversation: &Conversation<'_>) -> Result<(), String> {
        if self.reasoning_open {
            self.reasoning_open = false;
            delta(
                conversation.window,
                conversation.request,
                conversation.output,
                &mut self.reasoning,
                "",
                true,
                true,
            )
            .await?;
            event(conversation.output, json!({"type":"reasoning-end"}))?;
        }
        Ok(())
    }

    fn decode(&mut self, protocol: Protocol, frame: &Value, session: &str) -> Update {
        let frame = frame.get("payload").unwrap_or(frame);
        let data = if protocol.v2() {
            &frame["data"]
        } else {
            &frame["properties"]
        };
        let kind = frame["type"].as_str().unwrap_or_default();
        let part = &data["part"];
        let info = &data["info"];
        let owner = [data, part, info].into_iter().find_map(|value| {
            value["sessionID"]
                .as_str()
                .or_else(|| value["sessionId"].as_str())
        });
        if owner != Some(session) {
            return Update::Ignore;
        }
        if protocol.v2() {
            return match kind {
                "session.text.delta" => text_update(&data["delta"], false),
                "session.reasoning.delta" => text_update(&data["delta"], true),
                "session.reasoning.ended" => Update::EndReasoning,
                "session.execution.started" => Update::Started,
                "session.execution.succeeded" | "session.execution.interrupted" => Update::Idle,
                "session.execution.failed" => Update::Error,
                _ => Update::Ignore,
            };
        }
        match kind {
            "message.updated" => {
                if let (Some(id), Some(role)) = (info["id"].as_str(), info["role"].as_str()) {
                    self.messages.insert(id.into(), role.into());
                }
                Update::Ignore
            }
            "message.part.updated" | "message.part.delta" => self.part(kind, data, part),
            "session.status" if data["status"]["type"] == "busy" => Update::Started,
            "session.idle" => Update::Idle,
            "session.error" => Update::Error,
            "permission.updated" | "permission.asked" => Update::Permission {
                id: data["id"].as_str().unwrap_or_default().to_owned(),
                legacy: kind == "permission.updated",
            },
            _ => Update::Ignore,
        }
    }

    fn part(&mut self, kind: &str, data: &Value, part: &Value) -> Update {
        let updated = kind == "message.part.updated";
        let message = [data, part].into_iter().find_map(|value| {
            value["messageID"]
                .as_str()
                .or_else(|| value["messageId"].as_str())
        });
        if message
            .and_then(|id| self.messages.get(id))
            .is_some_and(|role| role != "assistant")
        {
            return Update::Ignore;
        }
        let id = if updated {
            part["id"].as_str()
        } else {
            data["partID"].as_str().or_else(|| data["partId"].as_str())
        };
        let existing = id.and_then(|id| self.parts.get(id)).copied();
        let reasoning = if updated {
            match part["type"].as_str() {
                Some("reasoning") => true,
                Some("text") => false,
                _ => return Update::Ignore,
            }
        } else if let Some((reasoning, _)) = existing {
            reasoning
        } else {
            match data["field"].as_str() {
                Some("text" | "content") => false,
                Some("reasoning" | "thinking") => true,
                _ => return Update::Ignore,
            }
        };
        let offset = existing.map(|(_, offset)| offset).unwrap_or_default();
        let (text, length) = if let Some(delta) = data["delta"].as_str() {
            (delta, offset.saturating_add(delta.len()))
        } else if let Some(snapshot) = part["text"].as_str() {
            (
                snapshot.get(offset..).unwrap_or(""),
                offset.max(snapshot.len()),
            )
        } else {
            ("", offset)
        };
        if let Some(id) = id {
            self.parts.insert(id.into(), (reasoning, length));
        }
        if text.is_empty() {
            Update::Ignore
        } else if reasoning {
            Update::Reasoning(text.into())
        } else {
            Update::Text(text.into())
        }
    }
}

fn text_update(value: &Value, reasoning: bool) -> Update {
    match value.as_str().filter(|value| !value.is_empty()) {
        Some(text) if reasoning => Update::Reasoning(text.into()),
        Some(text) => Update::Text(text.into()),
        None => Update::Ignore,
    }
}
