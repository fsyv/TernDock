use std::{
    fs, io,
    path::{Path, PathBuf},
};

use ring::digest::{SHA256, digest};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};

use super::super::{cursor_binary, cursor_shim_launch, error};
use super::{
    Authority, Connection, Environment, PrivateThread, Request, Turns, combined_prompt, delta,
    event, prepare_input, private_session, valid_id, verify,
};

const SESSION_PREFIX: &str = "netcatty-sdk-session:";
const AUTH_MODE: &str = "NETCATTY_CURSOR_AUTH_MODE";

fn child_directory(parent: &Path, name: &str) -> io::Result<PathBuf> {
    let directory = parent.join(name);
    match fs::create_dir(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    if !fs::symlink_metadata(&directory)?.is_dir() || directory.canonicalize()? != directory {
        return Err(io::Error::other(
            "Cursor workspace must be a local application directory",
        ));
    }
    Ok(directory)
}

fn workspace(window: &WebviewWindow, chat: &str) -> Result<PathBuf, String> {
    let name: String = digest(&SHA256, chat.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    window
        .state::<crate::temp_dirs::TempDirs>()
        .with_directory(|temp| {
            let root = child_directory(&temp.canonicalize()?, "cursor-cli")?;
            child_directory(&root, &name)
        })
        .map_err(error)
}

fn model_arg(model: Option<&str>) -> Result<String, String> {
    let model = model.unwrap_or("auto").trim();
    let model = if model.is_empty() { "auto" } else { model };
    if model.len() > 512 || model.chars().any(char::is_control) {
        return Err("Invalid Cursor model identifier".into());
    }
    if !model.contains('?')
        && let Some((id, level)) = model.rsplit_once('/')
        && !id.is_empty()
        && matches!(
            level.to_ascii_lowercase().as_str(),
            "low" | "medium" | "high" | "xhigh"
        )
    {
        return Ok(format!("{id}?effort={}", level.to_ascii_lowercase()));
    }
    Ok(model.to_owned())
}

fn resume_id(value: &str, cli: &Path) -> Option<String> {
    let payload = value.trim().strip_prefix(SESSION_PREFIX)?;
    if payload.len() > 4096 {
        return None;
    }
    let identity: Value = serde_json::from_str(
        &percent_encoding::percent_decode_str(payload)
            .decode_utf8()
            .ok()?,
    )
    .ok()?;
    if identity["v"] != 1
        || identity["backend"] != "cursor"
        || identity["runtime"] != "sdk"
        || identity["authMode"] != "cli-login"
        || identity["cliMode"] != "ask"
        || !identity["binPath"]
            .as_str()
            .is_some_and(|path| Path::new(path) == cli)
    {
        return None;
    }
    identity["id"]
        .as_str()
        .filter(|id| valid_id(id))
        .map(str::to_owned)
}

pub(super) async fn run(
    window: &WebviewWindow,
    request: &Request,
    output: &Channel<Value>,
) -> Result<(), String> {
    let auth = request
        .agent_env
        .as_ref()
        .and_then(|env| env.get(AUTH_MODE));
    if auth.map(String::as_str) != Some("cli-login")
        || request.permission_mode.as_deref() != Some("observer")
    {
        return Err("Cursor CLI conversations require CLI login and Observer mode".into());
    }
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(error)?
        .for_catalog(request.agent_env.as_ref(), "cursor");
    let cli = cursor_binary(&env, request.agent_command.as_deref())
        .ok_or("Cursor Agent CLI not found. Install cursor-agent and sign in, then retry.")?;
    let (binary, script) = match cursor_shim_launch(&cli) {
        Some((binary, script)) => (binary, Some(script)),
        None if cli
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("exe")) =>
        {
            (cli.clone(), None)
        }
        None => return Err("Cursor Agent CLI executable could not be resolved".into()),
    };
    let cwd = workspace(window, &request.chat_session_id)?;
    let protected = private_session(window, &request.chat_session_id).await?;
    let profile = serde_json::to_vec(&(
        &binary,
        &script,
        env.home(),
        env.get("USERPROFILE"),
        env.get("XDG_CONFIG_HOME"),
        env.get("CURSOR_DATA_DIR"),
    ))
    .map_err(error)?;
    let authority = Authority::Cursor {
        cli: cli.clone(),
        workspace: cwd.clone(),
        profile: digest(&SHA256, &profile).as_ref().to_vec(),
        protected,
    };
    let previous = request
        .existing_session_id
        .as_deref()
        .and_then(|value| resume_id(value, &cli));
    let state = window.state::<Turns>();
    let (remembered, changed_profile) = {
        let threads = state.1.lock().unwrap();
        match threads.get(&request.chat_session_id) {
            Some(thread) if thread.authority == authority => (Some(thread.thread.clone()), false),
            Some(_) => (None, true),
            None => (None, false),
        }
    };
    if protected && previous.is_some() && previous != remembered {
        return Err(
            "AI privacy cannot safely resume this Cursor session. Start a new conversation.".into(),
        );
    }
    let resume = remembered.or(previous.filter(|_| !changed_profile));
    let mut stages = Vec::new();
    let attachments = request.images.clone().unwrap_or_default();
    let input = prepare_input(
        window,
        &request.chat_session_id,
        combined_prompt(request, resume.is_none()),
        attachments,
        &mut stages,
    )
    .await?;
    let prompt = input[0]["text"]
        .as_str()
        .ok_or("Cursor prompt is unavailable")?;
    let model = format!("--model={}", model_arg(request.model.as_deref())?);
    let workspace = format!("--workspace={}", cwd.display());
    let resume_arg = resume.as_ref().map(|id| format!("--resume={id}"));
    let mut args = vec![
        "--print",
        "--mode",
        "ask",
        "--output-format",
        "stream-json",
        "--stream-partial-output",
        &model,
        &workspace,
    ];
    args.extend(resume_arg.as_deref());
    args.extend(["--", prompt]);
    verify(window)?;
    if private_session(window, &request.chat_session_id).await? != protected {
        return Err("AI privacy settings changed while preparing the Cursor request".into());
    }
    verify(window)?;
    let mut child =
        Connection::spawn_in(&binary, script.as_deref(), &args, &env, false, Some(&cwd))
            .map_err(|_| "Cursor Agent CLI could not launch")?;
    child.close_input();

    let mut text = String::new();
    let mut thinking = String::new();
    let mut has_reasoning = false;
    let mut streamed = false;
    let mut session = None;
    loop {
        let message = child.next_message().await.map_err(|_| {
            "Cursor Agent CLI closed before completing the turn. Check the CLI login and provider settings."
        })?;
        verify(window)?;
        let kind = message["type"].as_str().unwrap_or_default();
        if has_reasoning
            && (matches!(kind, "assistant" | "result" | "error")
                || kind == "thinking" && message["subtype"] == "completed")
        {
            delta(window, request, output, &mut thinking, "", true, true).await?;
            event(output, json!({"type":"reasoning-end"}))?;
            has_reasoning = false;
        }
        if matches!(kind, "system" | "result")
            && let Some(id) = message["session_id"].as_str().filter(|id| valid_id(id))
            && session.as_deref() != Some(id)
        {
            session = Some(id.to_owned());
            state.1.lock().unwrap().insert(
                request.chat_session_id.clone(),
                PrivateThread {
                    thread: id.into(),
                    authority: authority.clone(),
                },
            );
            event(
                output,
                json!({"type":"session-id","sessionId":id,"sdkBackend":"cursor",
                "binPath":cli,"runtime":"sdk","authMode":"cli-login","cliMode":"ask"}),
            )?;
        }
        match kind {
            "thinking" if message["subtype"] != "completed" => {
                if let Some(chunk) = message["text"].as_str().filter(|chunk| !chunk.is_empty()) {
                    delta(window, request, output, &mut thinking, chunk, true, false).await?;
                    has_reasoning = true;
                }
            }
            "assistant"
                if message["model_call_id"].is_null()
                    && (!streamed
                        || message["timestamp_ms"]
                            .as_u64()
                            .is_some_and(|time| time > 0)) =>
            {
                for block in message["message"]["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    if block["type"] == "text"
                        && let Some(chunk) =
                            block["text"].as_str().filter(|chunk| !chunk.is_empty())
                    {
                        delta(window, request, output, &mut text, chunk, false, false).await?;
                        streamed = true;
                    }
                }
            }
            "error" | "result"
                if kind == "error"
                    || message["is_error"] == true
                    || message["subtype"] == "error" =>
            {
                return Err("Cursor Agent CLI could not complete the turn. Check the CLI login and model settings.".into());
            }
            "result" => {
                delta(window, request, output, &mut text, "", false, true).await?;
                child.finish().await;
                return Ok(());
            }
            _ => {}
        }
    }
}
