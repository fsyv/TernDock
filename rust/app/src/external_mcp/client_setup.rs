use std::{
    fs, io,
    io::{Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use rquickjs::{CatchResultExt, Context, Function, Promise, Runtime, function::Func};
use serde_json::{Value, json};
use tauri::{AppHandle, Manager};

use crate::{
    ai_cli_discovery::{environment::Environment, run_mcp_setup},
    app_lock::AppLock,
};

use super::{discovery_path, launcher, write_file};

const ENTRY: &str = "netcatty-external";
const MANAGED: &str = "managed-by: netcatty";
const SKILL: &str = r#"---
name: netcatty-mcp
description: Use TernDock MCP to inspect scoped terminals and saved hosts or operate authorized remote desktops, including desktop extensions.
metadata:
  managed-by: netcatty
---

# TernDock MCP

- Call `get_environment` first. Match the user's target by hostname or label and pass its exact sessionId.
- Use `terminal_read_context` for a terminal's visible text or scrollback. Use `vault_hosts_list` to search saved host metadata.
- On RDP, VNC, Sunshine and authorized desktop extensions, inspect `remote_desktop_read_screen` before input. The optional grid uses 0-1000 coordinates across the entire desktop, even when cropping.
- Send `remote_desktop_act` only for user-requested interaction. Pass actions as a JSON string of 1 to 12 steps. Inspect the returned image before acting again. Do not repeat completed steps when a screenshot fails.
- On a full desktop, verify the focused field before typing. Do not append a newline. Before submitting or executing text, inspect the resulting window, field and text. Use a separate call for Enter or the submit button. Stop if focus changes or the image is stale.
- Stop for user intervention, a privacy lock, view-only mode, denied approvals or scope errors. Never approve your own requests.
"#;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(10);
const SETUP_TIMEOUT: Duration = Duration::from_secs(35);
static SETUP: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(super) async fn request(app: &AppHandle, input: &Value) -> Result<Value, String> {
    let action = match input["action"].as_str() {
        Some("prompt") => "prompt",
        Some("status") => "status",
        Some("add") => "add",
        _ => return Err("Invalid external MCP setup action".into()),
    };
    let client = match input["client"].as_str() {
        Some("codex") => "codex",
        Some("claude") => "claude",
        Some("grok") => "grok",
        _ if action == "prompt" => "",
        _ => return Err("Invalid external MCP client".into()),
    };
    let _setup = SETUP.lock().await;
    let app = app.clone();
    let worker = tokio::runtime::Handle::current();
    tauri::async_runtime::spawn_blocking(move || run(app, client, action, worker))
        .await
        .map_err(|error| error.to_string())?
}

fn run(
    app: AppHandle,
    client: &'static str,
    action: &'static str,
    worker: tokio::runtime::Handle,
) -> Result<Value, String> {
    app.state::<AppLock>().require_unlocked()?;
    let asset = app
        .asset_resolver()
        .get("rust-host/external-mcp-setup.js".into())
        .ok_or("External MCP setup runtime is unavailable")?;
    let discovery = discovery_path(&app)?;
    let command = std::env::current_exe().map_err(|error| error.to_string())?;
    let environment = Environment::read();
    let home = environment
        .get("USERPROFILE")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| environment.home())
        .ok_or("External MCP client home directory is unavailable")?;
    let binary = environment.resolve(client);
    let root = skill_root(client, &home, &environment);
    let input = json!({"client":client,"action":action,"launcherPath":command,"discoveryPath":discovery,
        "launcherEnv":launcher::environment(&discovery),
        "skillContent":SKILL,"homeDir":home,"cliPath":binary});
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    runtime.set_memory_limit(32 * 1024 * 1024);
    runtime.set_max_stack_size(512 * 1024);
    let started = Instant::now();
    runtime.set_interrupt_handler(Some(Box::new(move || started.elapsed() >= SETUP_TIMEOUT)));
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    let host_app = app.clone();
    let result = context.with(|ctx| {
        let execute = || -> rquickjs::Result<String> {
            let globals = ctx.globals();
            globals.set(
                "__netcattyMcpSetup",
                Func::from(move |operation: String, args: String| {
                    let response = host_app
                        .state::<AppLock>()
                        .require_unlocked()
                        .and_then(|()| match operation.as_str() {
                            "skillStatus" => skill_status(&root),
                            "installSkill" if action == "add" => install_skill(&root),
                            "run" => {
                                let args = serde_json::from_str::<Vec<String>>(&args)
                                    .map_err(|_| "Invalid client command arguments".to_string())?;
                                let args: Vec<_> = args.iter().map(String::as_str).collect();
                                validate_command(client, action, &args, &command, &discovery)?;
                                let binary =
                                    binary.as_deref().ok_or("External MCP CLI is unavailable")?;
                                let remaining = SETUP_TIMEOUT
                                    .saturating_sub(started.elapsed())
                                    .min(COMMAND_TIMEOUT);
                                worker.block_on(run_mcp_setup(
                                    binary,
                                    &args,
                                    &environment,
                                    remaining,
                                ))
                            }
                            _ => Err("Unsupported External MCP setup operation".into()),
                        });
                    match response {
                        Ok(value) => json!({"ok":true,"value":value}),
                        Err(error) => json!({"ok":false,"error":error}),
                    }
                    .to_string()
                }),
            )?;
            ctx.eval::<(), _>(asset.bytes)?;
            let execute: Function = globals.get("NetcattyMcpSetup")?;
            execute
                .call::<_, Promise>((input.to_string(),))?
                .finish::<String>()
        };
        execute().catch(&ctx).map_err(|error| error.to_string())
    })?;
    app.state::<AppLock>().require_unlocked()?;
    serde_json::from_str(&result).map_err(|error| error.to_string())
}

fn validate_command(
    client: &str,
    action: &str,
    args: &[&str],
    launcher: &Path,
    discovery: &Path,
) -> Result<(), String> {
    let env = format!("{}={}", launcher::DISCOVERY_ENV, discovery.display());
    let mode = format!("{}=1", launcher::STDIO_ENV);
    let launcher = launcher
        .to_str()
        .ok_or("Invalid external MCP launcher path")?;
    let (mut add, flag) = match client {
        "codex" => (vec!["mcp", "add", ENTRY], "--env"),
        "claude" => (vec!["mcp", "add", "-s", "user", ENTRY], "-e"),
        "grok" => (vec!["mcp", "add", ENTRY], "-e"),
        _ => return Err("Invalid external MCP client".into()),
    };
    add.extend([flag, env.as_str(), flag, mode.as_str(), "--", launcher]);
    let read = match client {
        "codex" => args == ["mcp", "list", "--json"],
        "claude" => args == ["mcp", "get", ENTRY],
        "grok" => args == ["mcp", "list", "--json"] || args == ["mcp", "list"],
        _ => false,
    };
    let remove = matches!(
        (client, args),
        (
            "claude",
            ["mcp", "remove", "-s", "user" | "local" | "project", ENTRY]
        ) | ("codex" | "grok", ["mcp", "remove", ENTRY])
    );
    if read || (action == "add" && (args == add || remove)) {
        Ok(())
    } else {
        Err("Unsupported external MCP client command".into())
    }
}

fn skill_root(client: &str, home: &Path, env: &Environment) -> PathBuf {
    let folder = match client {
        "claude" => env.config_directory("CLAUDE_CONFIG_DIR", ".claude"),
        "grok" => env
            .get("GROK_HOME")
            .map(str::trim)
            .filter(|path| !path.is_empty())
            .map(|path| {
                if path == "~" {
                    home.into()
                } else {
                    home.join(
                        path.strip_prefix("~/")
                            .or_else(|| path.strip_prefix("~\\"))
                            .unwrap_or(path),
                    )
                }
            })
            .or_else(|| Some(home.join(".grok"))),
        _ => Some(home.join(".agents")),
    }
    .unwrap_or_else(|| home.join(".claude"));
    folder.join("skills").join("netcatty-mcp")
}

fn metadata(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn skill_status(root: &Path) -> Result<Value, String> {
    let path = root.join("SKILL.md");
    let empty = || json!({"installed":false,"managed":false,"conflict":false,"skillPath":path});
    let status = |target| metadata(target).map_err(|error| error.to_string());
    let valid_dir =
        status(root)?.is_none_or(|meta| meta.is_dir() && !crate::temp_dirs::linked(&meta));
    if !valid_dir {
        return Ok(
            json!({"installed":false,"managed":false,"conflict":true,"skillPath":path,
            "reason":"The Netcatty skill directory is not a regular directory."}),
        );
    }
    let Some(file) = status(&path)? else {
        return Ok(empty());
    };
    if !file.is_file() || crate::temp_dirs::linked(&file) || file.len() > 64 * 1024 {
        return Ok(
            json!({"installed":false,"managed":false,"conflict":true,"skillPath":path,
            "reason":"The Netcatty SKILL.md path is not a regular skill file."}),
        );
    }
    let mut content = Vec::new();
    fs::File::open(&path)
        .and_then(|file| file.take(64 * 1024 + 1).read_to_end(&mut content))
        .map_err(|error| error.to_string())?;
    let managed = str::from_utf8(&content).is_ok_and(|content| content.contains(MANAGED));
    Ok(
        json!({"installed":content == SKILL.as_bytes(),"managed":managed,"conflict":!managed,"skillPath":path,
        "reason":if managed { None } else { Some("An unmanaged skill already exists at this path.") }}),
    )
}

fn install_skill(root: &Path) -> Result<Value, String> {
    let state = skill_status(root)?;
    if state["conflict"] == true {
        return Err(state["reason"]
            .as_str()
            .unwrap_or("Conflicting skill")
            .into());
    }
    if state["installed"] == true {
        return Ok(state);
    }
    let path = root.join("SKILL.md");
    if state["managed"] == true {
        write_file(&path, SKILL.as_bytes())?;
    } else {
        fs::create_dir_all(root).map_err(|error| error.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(root).map_err(|error| error.to_string())?;
        temp.write_all(SKILL.as_bytes())
            .map_err(|error| error.to_string())?;
        temp.persist_noclobber(path)
            .map_err(|error| error.to_string())?;
    }
    skill_status(root)
}
