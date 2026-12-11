use std::{
    path::PathBuf,
    time::{Duration, Instant},
};

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};

use crate::ai_cli_discovery::{
    codebuddy_catalog::{self, EFFORTS},
    environment::catalog_env_keys,
};

use super::{
    Active, Authority, Connection, Environment, PrivateThread, Request, Turns,
    claude::{Decoder, Message, prepare_attachments, resume_id},
    combined_prompt, delta, event, forms, privacy, private_session, verify,
};

const STARTUP: Duration = Duration::from_secs(25);

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub(super) struct Options {
    effort: Option<String>,
    max_turns: Option<serde_json::Number>,
    fallback_model: Option<String>,
    persist_session: Option<bool>,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Profile {
    binary: PathBuf,
    script: Option<PathBuf>,
    cwd: PathBuf,
    credentials: [u8; 32],
    protected: bool,
    persist: bool,
}

pub(super) struct Session {
    owner: String,
    profile: Profile,
    launch: LaunchOptions,
    id: String,
    process: Connection,
    touched: Instant,
}

impl Session {
    pub(super) fn owner(&self) -> &str {
        &self.owner
    }
}

#[derive(PartialEq, Eq)]
struct LaunchOptions {
    flags: Vec<String>,
    thinking_budget: Option<u64>,
    native_questions: bool,
}

pub(super) async fn run(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
) -> Result<(), String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|_| "Could not determine the CodeBuddy environment")?
        .for_catalog(request.agent_env.as_ref(), "codebuddy");
    let (binary, script) = codebuddy_catalog::launch(&env, request.agent_command.as_deref())?;
    let cwd = request
        .cwd
        .clone()
        .or_else(|| env.home())
        .filter(|path| path.is_absolute() && path.is_dir())
        .ok_or("CodeBuddy working directory is unavailable")?;
    let protected = private_session(window, &request.chat_session_id).await?;
    let defaults = Options::default();
    let options = request.codebuddy_options.as_ref().unwrap_or(&defaults);
    let profile = Profile {
        binary,
        script,
        cwd,
        protected,
        persist: options.persist_session != Some(false),
        credentials: profile_digest(&env)?,
    };
    let cli_path = profile.script.as_deref().unwrap_or(&profile.binary);
    let thinking = request
        .agent_env
        .as_ref()
        .and_then(|vars| vars.get("NETCATTY_CODEBUDDY_THINKING"))
        .map(String::as_str)
        .or_else(|| env.get("NETCATTY_CODEBUDDY_THINKING"));
    let mut launch = turn_options(request.model.as_deref(), options, thinking)?;
    launch.native_questions = request.allow_native_user_questions == Some(true);
    let authority = Authority::CodeBuddy(profile.clone());
    let mut previous = request
        .existing_session_id
        .as_deref()
        .and_then(|id| resume_id("codebuddy", id, cli_path, request.agent_command.as_deref()));
    let state = window.state::<Turns>();
    let remembered = {
        let known = state.1.lock().unwrap();
        match known.get(&request.chat_session_id) {
            Some(thread) if thread.authority == authority => Some(thread.thread.clone()),
            Some(thread) if previous.as_ref() == Some(&thread.thread) && !protected => {
                previous = None;
                None
            }
            _ => None,
        }
    };
    if protected && previous.is_some() && previous != remembered {
        return Err(
            "AI privacy cannot safely resume this CodeBuddy session. Start a new conversation."
                .into(),
        );
    }
    let images: Vec<_> = request
        .images
        .iter()
        .flatten()
        .filter(|image| {
            image["mediaType"].as_str().is_some_and(|kind| {
                matches!(
                    kind.to_ascii_lowercase().as_str(),
                    "image/jpeg" | "image/png" | "image/gif" | "image/webp"
                )
            }) && image["base64Data"]
                .as_str()
                .is_some_and(|data| !data.is_empty())
        })
        .cloned()
        .collect();
    if protected && !images.is_empty() {
        return Err("AI privacy does not support direct agent attachments. Remove the attachment before continuing.".into());
    }
    let attachments =
        prepare_attachments(&images).map_err(|error| error.replace("Claude Code", "CodeBuddy"))?;
    let session = state
        .3
        .lock()
        .unwrap()
        .remove(&request.chat_session_id)
        .filter(|session| session.profile == profile && session.launch == launch)
        .and_then(|mut session| session.process.is_running().then_some(session));
    let resume = if profile.persist {
        remembered.or(previous)
    } else {
        None
    };
    let history = combined_prompt(request, session.is_none() && resume.is_none());
    let mut session = match session {
        Some(session) => session,
        None => {
            let id = resume
                .clone()
                .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
            let process = tokio::time::timeout(
                STARTUP,
                start(&env, &profile, &launch, &id, resume.is_some()),
            );
            let process = tokio::select! {
                biased;
                _ = turn.interrupt.cancelled() => return Ok(()),
                result = process => result.map_err(|_| "CodeBuddy startup timed out")??,
            };
            Session {
                owner: window.label().into(),
                profile,
                launch,
                id,
                process,
                touched: Instant::now(),
            }
        }
    };
    session.owner = window.label().into();
    verify(window)?;
    if private_session(window, &request.chat_session_id).await? != protected {
        return Err("AI privacy settings changed during CodeBuddy startup".into());
    }
    let prompt = privacy(window, &request.chat_session_id, "redact", &history).await?;
    if turn.interrupt.is_cancelled() {
        remember_session(&state, request, session, turn);
        return Ok(());
    }
    send_prompt(&mut session.process, &prompt, attachments).await?;
    let mut decoder =
        Decoder::with_native_questions(request.allow_native_user_questions == Some(true));
    let mut pending_text = String::new();
    let mut pending_thinking = String::new();
    loop {
        let frame = tokio::select! {
            biased;
            _ = turn.interrupt.cancelled() => {
                if interrupt(&mut session.process, &session.id).await {
                    remember_session(&state, request, session, turn);
                }
                return Ok(());
            }
            result = session.process.next_message() => result,
        }.map_err(|_| {
            "CodeBuddy closed before completing the turn. Check the CLI login and provider settings."
        })?;
        verify(window)?;
        if frame["type"] == "control_request" {
            let response = control_request(window, request, output, turn, &frame).await?;
            session.process.write(response).await?;
            continue;
        }
        let fallback = result_fallback(&frame);
        for message in decode(&mut decoder, &frame, fallback.as_deref())? {
            match message {
                Message::Session(id) if id == session.id => {
                    state.1.lock().unwrap().insert(
                        request.chat_session_id.clone(),
                        PrivateThread {
                            thread: id.clone(),
                            authority: authority.clone(),
                        },
                    );
                    let bin = session
                        .profile
                        .script
                        .as_deref()
                        .unwrap_or(&session.profile.binary);
                    event(
                        output,
                        json!({"type":"session-id","sessionId":id,
                        "sdkBackend":"codebuddy","binPath":bin,"runtime":"sdk"}),
                    )?;
                }
                Message::Session(_) => {
                    return Err("CodeBuddy returned a different conversation identifier".into());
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
                    status(window, request, output, &frame).await?;
                    remember_session(&state, request, session, turn);
                    return Ok(());
                }
            }
        }
        status(window, request, output, &frame).await?;
    }
}

async fn control_request(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    turn: &Active,
    frame: &Value,
) -> Result<Value, String> {
    let id = frame["request_id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512)
        .ok_or("Invalid CodeBuddy control request")?;
    let payload = &frame["request"];
    let response = match payload["subtype"].as_str() {
        Some("elicitation_create") => {
            let mode = payload["mode"].as_str().unwrap_or("form");
            if mode != "form" {
                json!({"action":"cancel"})
            } else {
                let form = json!({"mode":mode,"message":payload["message"],"requestedSchema":payload["requestedSchema"]});
                let reply = forms::ask(window, request, output, turn, form, None).await?;
                if reply.action == forms::Action::Accept {
                    json!({"action":reply.action,"content":reply.content})
                } else {
                    json!({"action":reply.action})
                }
            }
        }
        Some("can_use_tool") => {
            let mut response = json!({"allowed":false,"reason":"CodeBuddy tool execution was denied",
                "tool_use_id":payload["tool_use_id"]});
            if request.allow_native_user_questions == Some(true)
                && payload["tool_name"] == "AskUserQuestion"
            {
                let questions = &payload["input"]["questions"];
                let form = forms::original("form", questions, &Value::Null)?;
                let reply =
                    forms::ask(window, request, output, turn, form, Some(questions)).await?;
                response["reason"] = json!("No answer was provided to AskUserQuestion.");
                if reply.action == forms::Action::Accept {
                    let result = forms::original("answers", questions, &reply.content)?;
                    if result["outcome"] == "accepted" {
                        let mut answers = serde_json::Map::new();
                        for (question, labels) in
                            result["answers"].as_object().into_iter().flatten()
                        {
                            let answer = result["annotations"][question]["notes"]
                                .as_str()
                                .map(str::to_owned)
                                .unwrap_or_else(|| {
                                    labels
                                        .as_array()
                                        .into_iter()
                                        .flatten()
                                        .filter_map(Value::as_str)
                                        .collect::<Vec<_>>()
                                        .join(", ")
                                });
                            answers.insert(question.clone(), json!(answer));
                        }
                        let mut input = payload["input"].clone();
                        input["answers"] = Value::Object(answers);
                        response = json!({"allowed":true,"updatedInput":input,"tool_use_id":payload["tool_use_id"]});
                    }
                }
            }
            response
        }
        _ => return Err("Unsupported CodeBuddy control request".into()),
    };
    Ok(
        json!({"type":"control_response","response":{"subtype":"success","request_id":id,"response":response}}),
    )
}

fn remember_session(state: &Turns, request: &Request, mut session: Session, turn: &Active) {
    let mut sessions = state.3.lock().unwrap();
    if turn.cancel.is_cancelled() {
        return;
    }
    if sessions.len() >= 16
        && let Some(oldest) = sessions
            .iter()
            .min_by_key(|(_, session)| session.touched)
            .map(|(key, _)| key.clone())
    {
        sessions.remove(&oldest);
    }
    session.touched = Instant::now();
    sessions.insert(request.chat_session_id.clone(), session);
}

async fn interrupt(child: &mut Connection, session_id: &str) -> bool {
    let stop = async {
        let id = uuid::Uuid::new_v4().to_string();
        child
            .write(json!({"type":"control_request","request_id":id,"request":{
                "subtype":"interrupt","session_id":session_id,"reason":"Interrupted by user"
            }}))
            .await?;
        let mut acknowledged = false;
        let mut completed = false;
        while !acknowledged || !completed {
            let frame = child.next_message().await?;
            match frame["type"].as_str() {
                Some("control_request") => {
                    return Err("Unexpected CodeBuddy interaction".to_owned());
                }
                Some("control_response") if frame["response"]["request_id"] == id => {
                    if frame["response"]["subtype"] != "success" {
                        return Err("CodeBuddy rejected the interrupt".into());
                    }
                    acknowledged = true;
                }
                Some("result") => completed = true,
                _ => {}
            }
        }
        Ok(())
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(5), stop).await,
        Ok(Ok(()))
    )
}

fn profile_digest(env: &Environment) -> Result<[u8; 32], String> {
    let serialized = serde_json::to_vec(&(
        env.home(),
        catalog_env_keys("codebuddy")
            .iter()
            .map(|name| env.get(name))
            .collect::<Vec<_>>(),
    ))
    .map_err(|_| "Could not identify the CodeBuddy profile")?;
    Ok(ring::digest::digest(&ring::digest::SHA256, &serialized)
        .as_ref()
        .try_into()
        .expect("SHA-256 returns 32 bytes"))
}

async fn start(
    env: &Environment,
    profile: &Profile,
    options: &LaunchOptions,
    id: &str,
    resume: bool,
) -> Result<Connection, String> {
    let identity = if resume { "--resume" } else { "--session-id" };
    let mut args = codebuddy_catalog::STREAM_ARGS.to_vec();
    if options.native_questions {
        for (flag, value) in [
            ("--tools", "AskUserQuestion"),
            ("--permission-mode", "default"),
        ] {
            let index = args
                .iter()
                .position(|arg| *arg == flag)
                .expect("shared CodeBuddy CLI flag");
            args[index + 1] = value;
        }
    }
    args.extend(["--include-partial-messages", identity, id]);
    args.extend(options.flags.iter().map(String::as_str));
    if !profile.persist {
        args.push("--no-session-persistence");
    }
    let mut child = Connection::spawn_in(
        &profile.binary,
        profile.script.as_deref(),
        &args,
        &env.codebuddy_catalog_child()
            .with_codebuddy_thinking_budget(options.thinking_budget),
        false,
        Some(&profile.cwd),
    )
    .map_err(|_| "CodeBuddy could not launch")?;
    codebuddy_catalog::initialize(&mut child, Some(options.native_questions))
        .await
        .map_err(|_| "CodeBuddy could not initialize its session")?;
    Ok(child)
}

fn turn_options(
    model: Option<&str>,
    options: &Options,
    thinking: Option<&str>,
) -> Result<LaunchOptions, String> {
    let mut flags = Vec::new();
    let model = model.filter(|value| !value.trim().is_empty());
    let model_with_effort = model
        .and_then(|model| model.rsplit_once('/'))
        .map(|(model, effort)| (model, effort.to_ascii_lowercase()))
        .filter(|(model, effort)| !model.is_empty() && EFFORTS.contains(&effort.as_str()));
    let model = model_with_effort
        .as_ref()
        .map(|(model, _)| *model)
        .or(model);
    let effort = model_with_effort
        .as_ref()
        .map(|(_, effort)| effort.as_str())
        .or(options.effort.as_deref())
        .filter(|effort| EFFORTS.contains(effort));
    for (flag, model) in [
        ("model", model),
        (
            "fallback-model",
            options.fallback_model.as_deref().map(str::trim),
        ),
    ] {
        if let Some(model) = model.filter(|model| !model.is_empty()) {
            if model.len() > 512 || model.chars().any(char::is_control) {
                return Err("Invalid CodeBuddy model identifier".into());
            }
            flags.push(format!("--{flag}={model}"));
        }
    }
    if let Some(turns) = options
        .max_turns
        .as_ref()
        .and_then(serde_json::Number::as_u64)
        .filter(|turns| *turns > 0)
    {
        flags.push(format!("--max-turns={turns}"));
    }
    let thinking = thinking.unwrap_or_default().trim().to_ascii_lowercase();
    let thinking_budget = match thinking.as_str() {
        "enabled" => Some(16_000),
        value if value.starts_with("enabled:") => {
            let budget = value[8..].trim_start().trim_start_matches('+');
            let end = budget
                .find(|ch: char| !ch.is_ascii_digit())
                .unwrap_or(budget.len());
            Some(
                budget[..end]
                    .parse::<u64>()
                    .ok()
                    .filter(|value| *value > 0)
                    .unwrap_or(16_000),
            )
        }
        _ => None,
    };
    let mut settings = json!({"disableAllHooks":true});
    if thinking == "disabled" {
        settings["alwaysThinkingEnabled"] = json!(false);
    } else {
        if thinking == "adaptive" || thinking_budget.is_some() {
            settings["alwaysThinkingEnabled"] = json!(true);
        }
        if let Some(effort) = effort {
            flags.push(format!("--effort={effort}"));
        }
    }
    flags.extend(["--settings".into(), settings.to_string()]);
    Ok(LaunchOptions {
        flags,
        thinking_budget,
        native_questions: false,
    })
}

async fn send_prompt(
    child: &mut Connection,
    prompt: &str,
    mut attachments: Vec<Value>,
) -> Result<(), String> {
    let content = if attachments.is_empty() {
        json!(prompt)
    } else {
        attachments.insert(0, json!({"type":"text","text":prompt}));
        json!(attachments)
    };
    child
        .write(
            json!({"type":"user","session_id":"","parent_tool_use_id":null,
        "message":{"role":"user","content":content}}),
        )
        .await
        .map_err(|_| "CodeBuddy could not receive the prompt".into())
}

fn result_fallback(frame: &Value) -> Option<String> {
    if frame["type"] != "result" || frame["is_error"] == true || frame["subtype"] != "success" {
        return None;
    }
    frame["result"]
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            frame
                .get("structured_output")
                .and_then(|output| serde_json::to_string_pretty(output).ok())
        })
}

fn decode<'a>(
    decoder: &mut Decoder,
    frame: &'a Value,
    fallback: Option<&'a str>,
) -> Result<Vec<Message<'a>>, String> {
    if frame["type"] == "error" || frame["type"] == "assistant" && frame["error"].is_string() {
        return Err(
            "CodeBuddy execution failed. Check the CLI login and provider settings.".into(),
        );
    }
    decoder
        .decode_with_fallback(frame, fallback)
        .map_err(|error| match frame["subtype"].as_str() {
            Some("error_max_turns") => {
                "CodeBuddy stopped after reaching the maximum turn limit.".into()
            }
            Some("error_max_budget_usd") => {
                "CodeBuddy stopped after reaching the configured budget limit.".into()
            }
            _ => error.replace("Claude Code", "CodeBuddy"),
        })
}

async fn status(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
    frame: &Value,
) -> Result<(), String> {
    let status = match frame["type"].as_str() {
        Some("system" | "status") => frame["message"]
            .as_str()
            .filter(|message| !message.is_empty())
            .map(|message| message.chars().take(512).collect()),
        Some("result") => {
            let mut parts = Vec::new();
            if let Some(turns) = frame["num_turns"].as_u64().filter(|turns| *turns > 0) {
                parts.push(format!("{turns} turns"));
            }
            if let Some(cost) = frame["total_cost_usd"].as_f64().filter(|cost| *cost > 0.0) {
                parts.push(format!("${cost:.4}"));
            }
            (!parts.is_empty()).then(|| format!("CodeBuddy: {}", parts.join(", ")))
        }
        _ => None,
    };
    if let Some(status) = status {
        let display = privacy(window, &request.chat_session_id, "restoreStrict", &status).await?;
        event(output, json!({"type":"status","message":display}))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_codebuddy_reasoning_selection_and_thinking_mode() {
        let options = Options {
            effort: Some("low".into()),
            max_turns: Some(4.into()),
            fallback_model: Some(" fallback ".into()),
            persist_session: Some(false),
        };
        let launch =
            turn_options(Some("vendor/model/XHIGH"), &options, Some("enabled:12000")).unwrap();
        assert_eq!(launch.thinking_budget, Some(12_000));
        assert!(launch.flags.contains(&"--model=vendor/model".into()));
        assert!(launch.flags.contains(&"--effort=xhigh".into()));
        assert!(launch.flags.contains(&"--fallback-model=fallback".into()));
        assert!(launch.flags.contains(&"--max-turns=4".into()));
        assert_eq!(
            serde_json::from_str::<Value>(launch.flags.last().unwrap()).unwrap(),
            json!({"alwaysThinkingEnabled":true,"disableAllHooks":true})
        );
        let off = turn_options(Some("vendor/model"), &options, Some("disabled")).unwrap();
        assert!(!off.flags.iter().any(|flag| flag.starts_with("--effort")));
        assert_eq!(off.thinking_budget, None);
        assert_eq!(
            serde_json::from_str::<Value>(off.flags.last().unwrap()).unwrap(),
            json!({"alwaysThinkingEnabled":false,"disableAllHooks":true})
        );
    }

    #[test]
    fn keeps_codebuddy_result_fallback_and_turn_limit() {
        let mut decoder = Decoder::default();
        let result = json!({"type":"result","subtype":"success","structured_output":{"ok":true}});
        let text = result_fallback(&result).unwrap();
        assert_eq!(
            decode(&mut decoder, &result, Some(&text)).unwrap(),
            [Message::Text("{\n  \"ok\": true\n}"), Message::Done]
        );
        assert_eq!(
            decode(
                &mut Decoder::default(),
                &json!({"type":"result","is_error":true,"subtype":"error_max_turns"}),
                None
            )
            .unwrap_err(),
            "CodeBuddy stopped after reaching the maximum turn limit."
        );
        assert!(
            decode(
                &mut Decoder::default(),
                &json!({"type":"control_request","request":{"subtype":"can_use_tool"}}),
                None
            )
            .is_err()
        );
    }

    #[tokio::test]
    #[ignore = "requires the loopback provider from check-windows-codebuddy-chat.mjs"]
    async fn real_codebuddy_conversations_keep_context_across_turns_and_interrupts() {
        let env = Environment::read();
        let path = std::env::var("NETCATTY_TEST_CODEBUDDY_BINARY").unwrap();
        let (binary, script) = codebuddy_catalog::launch(&env, Some(&path)).unwrap();
        let mut profile = Profile {
            binary,
            script,
            cwd: env.home().unwrap(),
            credentials: profile_digest(&env).unwrap(),
            protected: false,
            persist: false,
        };
        let launch = turn_options(
            Some("netcatty-fixture"),
            &Options::default(),
            Some("disabled"),
        )
        .unwrap();
        let ephemeral_id = std::env::var("NETCATTY_TEST_CODEBUDDY_MEMORY_ID").unwrap();
        let timeout = Duration::from_secs(60);
        tokio::time::timeout(timeout, async {
            let mut child = start(&env, &profile, &launch, &ephemeral_id, false)
                .await
                .unwrap();
            for turn in 1..=2 {
                send_prompt(&mut child, &format!("Memory turn {turn}"), vec![])
                    .await
                    .unwrap();
                read_fixture_turn(&mut child, &ephemeral_id, turn).await;
            }
            send_prompt(&mut child, "Interrupt turn", vec![])
                .await
                .unwrap();
            while child.next_message().await.unwrap()["event"]["delta"]["type"] != "text_delta" {}
            assert!(interrupt(&mut child, &ephemeral_id).await);
            send_prompt(&mut child, "Continue after interrupt", vec![])
                .await
                .unwrap();
            read_fixture_turn(&mut child, &ephemeral_id, 4).await;
            child.close_input();
            child.finish().await;
            drop(child);

            profile.persist = true;
            let id = std::env::var("NETCATTY_TEST_CODEBUDDY_DISK_ID").unwrap();
            for (turn, resume) in [(5, false), (6, true)] {
                let mut child = start(&env, &profile, &launch, &id, resume).await.unwrap();
                send_prompt(&mut child, &format!("Saved turn {turn}"), vec![])
                    .await
                    .unwrap();
                read_fixture_turn(&mut child, &id, turn).await;
                child.close_input();
                child.finish().await;
            }
        })
        .await
        .unwrap();
    }

    async fn read_fixture_turn(child: &mut Connection, id: &str, turn: u32) {
        let mut decoder = Decoder::default();
        let mut streamed = 0;
        let mut text = String::new();
        let mut usage = false;
        let mut session_seen = false;
        loop {
            let frame = child.next_message().await.unwrap();
            if frame["event"]["delta"]["type"] == "text_delta" {
                streamed += 1;
            }
            let fallback = result_fallback(&frame);
            for message in decode(&mut decoder, &frame, fallback.as_deref()).unwrap() {
                match message {
                    Message::Session(session) => {
                        assert_eq!(session, id);
                        session_seen = true;
                    }
                    Message::Text(fragment) => text.push_str(fragment),
                    Message::Usage(event) => usage = event["outputTokens"].as_u64().unwrap() > 0,
                    Message::Done => {
                        assert_eq!(text, format!("Fixture answer {turn}."));
                        assert!(streamed >= 2 && usage && session_seen);
                        return;
                    }
                    _ => {}
                }
            }
        }
    }
}
