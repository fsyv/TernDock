mod codex_status;
mod codex_app_server;
mod claude_catalog;
mod catalog_store;
#[cfg(windows)]
mod codebuddy_catalog;
#[cfg(windows)]
mod codebuddy_settings;
mod mimo_catalog;
mod opencode_catalog;
mod copilot_catalog;
mod provider_models;
mod provider_server;
pub(crate) use codex_app_server::turns;
pub(crate) mod codex_login;
pub(crate) mod environment;

use std::collections::{HashMap, HashSet};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

use environment::Environment;

const VERSION_TIMEOUT: Duration = Duration::from_secs(15);
const CODEX_STATUS_TIMEOUT: Duration = Duration::from_secs(10);
const OUTPUT_LIMIT: usize = 10 * 1024 * 1024;

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", rename_all_fields = "camelCase")]
pub(crate) enum Request {
    Discover {
        api_key_present: Option<bool>,
    },
    Prewarm,
    Resolve {
        command: String,
        custom_path: Option<String>,
        api_key_present: Option<bool>,
    },
    CodexStatus {
        codex_path: Option<String>,
        agent_env: Option<HashMap<String, String>>,
    },
    CodexAppServerStatus {
        agent_command: Option<String>,
        agent_env: Option<HashMap<String, String>>,
    },
    #[cfg(windows)]
    CodebuddyAccountInfo {
        agent_command: Option<String>,
        agent_env: Option<HashMap<String, String>>,
    },
    #[cfg(windows)]
    CodebuddyMcpStatus {
        agent_command: Option<String>,
        agent_env: Option<HashMap<String, String>>,
    },
    #[cfg(windows)]
    CodebuddyPlugin { change: codebuddy_settings::Operation },
    SdkModels {
        sdk_backend: String,
        agent_command: Option<String>,
        agent_env: Option<HashMap<String, String>>,
        force: Option<bool>,
        cache_only: Option<bool>,
    },
}

#[derive(Clone, Copy)]
struct Agent {
    command: &'static str,
    name: &'static str,
    icon: &'static str,
    description: &'static str,
}

const AGENTS: &[Agent] = &[
    Agent {
        command: "claude",
        name: "Claude Code",
        icon: "claude",
        description: "Anthropic's agentic coding assistant",
    },
    Agent {
        command: "codex",
        name: "Codex CLI",
        icon: "openai",
        description: "OpenAI's coding agent",
    },
    Agent {
        command: "copilot",
        name: "GitHub Copilot CLI",
        icon: "copilot",
        description: "GitHub's coding agent CLI",
    },
    Agent {
        command: "agy",
        name: "Antigravity CLI",
        icon: "google",
        description: "Google Antigravity coding agent CLI via ACP",
    },
    Agent {
        command: "cursor",
        name: "Cursor",
        icon: "cursor",
        description: "Cursor's coding agent via Cursor SDK",
    },
    Agent {
        command: "opencode",
        name: "OpenCode",
        icon: "opencode",
        description: "Open source coding agent via the official OpenCode SDK",
    },
    Agent {
        command: "grok",
        name: "Grok Build",
        icon: "grok",
        description: "xAI's Grok Build coding agent CLI",
    },
    Agent {
        command: "codebuddy",
        name: "CodeBuddy Code",
        icon: "codebuddy",
        description: "Tencent's coding agent CLI (Agent SDK)",
    },
    Agent {
        command: "mimo",
        name: "MiMo Code",
        icon: "mimo",
        description: "Xiaomi's MiMo Code CLI, an OpenCode fork",
    },
];

#[cfg(test)]
async fn request(request: Request, version: &str) -> Result<Value, String> {
    request_with_catalog(request, version, None, None).await
}

pub(crate) async fn request_with_catalog(
    request: Request,
    version: &str,
    persisted_catalog: Option<&Path>,
    bundled_copilot: Option<&Path>,
) -> Result<Value, String> {
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|error| error.to_string())?;
    Ok(match request {
        Request::Prewarm => json!({"ok":true}),
        Request::Discover { api_key_present } => {
            discover(&env, api_key_present == Some(true)).await
        }
        Request::Resolve {
            command,
            custom_path,
            api_key_present,
        } => {
            resolve(
                &env,
                &command,
                custom_path.as_deref(),
                api_key_present == Some(true),
            )
            .await
        }
        Request::CodexStatus {
            codex_path,
            agent_env,
        } => codex_status::check(&env, codex_path.as_deref(), agent_env.as_ref()).await,
        Request::CodexAppServerStatus { agent_command, agent_env } => {
            codex_app_server::status(&env.with_status_homes(agent_env.as_ref()), agent_command.as_deref()).await
        }
        #[cfg(windows)]
        Request::CodebuddyAccountInfo { agent_command, agent_env } => {
            let env = env.for_catalog(agent_env.as_ref(), "codebuddy");
            codebuddy_catalog::account_info(&env, agent_command.as_deref()).await
        }
        #[cfg(windows)]
        Request::CodebuddyMcpStatus { agent_command, agent_env } => {
            let env = env.for_catalog(agent_env.as_ref(), "codebuddy");
            codebuddy_catalog::mcp_status(&env, agent_command.as_deref()).await
        }
        #[cfg(windows)]
        Request::CodebuddyPlugin { change } => codebuddy_settings::request(&env, change).await,
        Request::SdkModels {
            sdk_backend,
            agent_command,
            agent_env,
            force,
            cache_only,
        } => {
            let cursor_login = sdk_backend == "cursor"
                && agent_env.as_ref().is_some_and(|env| {
                    env.get("NETCATTY_CURSOR_AUTH_MODE")
                        .is_some_and(|mode| mode == "cli-login")
                });
            // The original Codex SDK catalog is empty and uses the App Server catalog.
            if matches!(sdk_backend.as_str(), "claude" | "codebuddy" | "codex" | "grok" | "agy" | "mimo" | "opencode" | "copilot") || cursor_login {
                codex_app_server::catalog(
                    &env,
                    &sdk_backend,
                    agent_command.as_deref(),
                    agent_env.as_ref(),
                    version,
                    codex_app_server::CatalogOptions {
                        force: force == Some(true),
                        cache_only: cache_only == Some(true),
                        persisted: persisted_catalog,
                        bundled_copilot,
                    },
                )
                .await
            } else {
                json!({"ok":true,"currentModelId":null,"models":[]})
            }
        }
    })
}

async fn discover(env: &Environment, cursor_key_present: bool) -> Value {
    let mut seen_paths = HashSet::new();
    let candidates = AGENTS.iter().copied().filter_map(|agent| {
        let path = if agent.command == "cursor" {
            codex_app_server::cursor_binary(env, None)
        } else {
            env.resolve(agent.command)
        }?;
        seen_paths.insert(path.clone()).then_some((agent, path))
    });
    let results: Vec<_> = futures_util::future::join_all(candidates.map(|(agent, path)| async move {
        let mut detected = if agent.command == "cursor" {
            cursor_presence(env, Some(path), cursor_key_present).await
        } else {
            let version = probe_version(&path, env).await?;
            let auth = auth_source(agent.command, env);
            json!({"path":path, "binPath":path, "version":version, "installed":true, "available":true,
                "authenticated":auth.is_some(), "authSource":auth})
        };
        detected["command"] = json!(agent.command);
        detected["name"] = json!(agent.name);
        detected["icon"] = json!(agent.icon);
        detected["description"] = json!(agent.description);
        detected["sdkBackend"] = json!(agent.command);
        detected["args"] = json!([]);
        Some(detected)
    })).await.into_iter().flatten().collect();
    json!(results)
}

async fn resolve(
    env: &Environment,
    command: &str,
    custom_path: Option<&str>,
    cursor_key_present: bool,
) -> Value {
    if !AGENTS.iter().any(|agent| agent.command == command) {
        return unavailable();
    }
    if command == "cursor" {
        return cursor_presence(
            env,
            codex_app_server::cursor_binary(env, custom_path),
            cursor_key_present,
        )
        .await;
    }
    let Some(path) = resolve_selected(env, command, custom_path) else {
        return unavailable();
    };
    let version = probe_version(&path, env).await;
    json!({"path":path,"binPath":path,"version":version,"available":version.is_some(),"installed":true})
}

fn unavailable() -> Value {
    json!({"path":null,"binPath":null,"version":null,"available":false,"installed":false})
}

fn resolve_selected(
    env: &Environment,
    command: &str,
    custom_path: Option<&str>,
) -> Option<PathBuf> {
    match custom_path.map(str::trim).filter(|path| !path.is_empty()) {
        Some(path) => environment::explicit_path(path),
        None => env.resolve(command),
    }
}

async fn cursor_presence(env: &Environment, binary: Option<PathBuf>, has_settings_key: bool) -> Value {
    let has_environment_key = env.has_value("CURSOR_API_KEY");
    let api_key_ok = has_settings_key || has_environment_key;
    let (cli_login_ok, email) = match binary.as_deref() {
        Some(path) => codex_app_server::cursor_login_status(env, path).await,
        None => (false, None),
    };
    let auth_source = if has_settings_key {
        Some("settings")
    } else if has_environment_key {
        Some("CURSOR_API_KEY")
    } else if cli_login_ok {
        Some("cli-login")
    } else {
        None
    };
    json!({"path":binary,"binPath":binary,"version":binary.as_ref().map(|_| "Cursor Agent CLI"),
        "available":cli_login_ok,"installed":binary.is_some(),"authenticated":auth_source.is_some(),"authSource":auth_source,
        "cliEmail":email,"cliBinPath":binary,"cliLoginOk":cli_login_ok,"apiKeyOk":api_key_ok,"sdkInstalled":false})
}

fn auth_source(command: &str, env: &Environment) -> Option<&'static str> {
    match command {
        "claude"
            if [
                "ANTHROPIC_API_KEY",
                "CLAUDE_CODE_OAUTH_TOKEN",
                "ANTHROPIC_AUTH_TOKEN",
            ]
            .iter()
            .any(|key| env.has_value(key)) =>
        {
            Some("env")
        }
        "claude"
            if env
                .config_directory("CLAUDE_CONFIG_DIR", ".claude")
                .is_some_and(|path| path.join(".credentials.json").is_file()) =>
        {
            Some("credentials-file")
        }
        "codebuddy" if env.has_value("CODEBUDDY_API_KEY") => Some("api-key"),
        "codebuddy" if env.has_value("CODEBUDDY_AUTH_TOKEN") => Some("auth-token"),
        "codebuddy" if codebuddy_config(env) => Some("settings-file"),
        "grok" if env.has_value("XAI_API_KEY") => Some("env"),
        "grok"
            if env
                .config_directory("GROK_CONFIG_DIR", ".grok")
                .is_some_and(|path| path.join("auth.json").is_file()) =>
        {
            Some("auth-file")
        }
        "opencode" => Some("opencode-config"),
        "mimo" => Some("mimo-config"),
        _ => None,
    }
}

fn codebuddy_config(env: &Environment) -> bool {
    let Some(home) = env.home() else { return false };
    let path = home.join(".codebuddy/settings.json");
    environment::read_bounded(&path)
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .is_some_and(|value| {
            ["authToken", "apiKeyHelper"].iter().any(|key| {
                value[key]
                    .as_str()
                    .is_some_and(|text| !text.trim().is_empty())
            })
        })
}

async fn probe_version(path: &Path, env: &Environment) -> Option<String> {
    let output = run(path, &["--version"], env, VERSION_TIMEOUT).await.ok()?;
    let merged = output.merged();
    let line = merged.lines().next()?.trim();
    (output.exit_code == Some(0) && plausible_version(line)).then_some(line.into())
}

fn plausible_version(value: &str) -> bool {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?:^|[^0-9])v?[0-9]+(?:\.[0-9]+){1,3}(?:[-+][0-9A-Za-z.-]+)?(?:$|[^0-9])")
            .unwrap()
    });
    static ERROR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)(?:Error|TypeError|ReferenceError|SyntaxError|ERR_[A-Z_]+)(?-u:\b)")
            .unwrap()
    });
    let lower = value.to_ascii_lowercase();
    !lower.starts_with("file://")
        && !lower.starts_with("node://")
        && !lower
            .strip_prefix("at")
            .is_some_and(|rest| rest.starts_with(char::is_whitespace))
        && !ERROR.is_match(value)
        && VERSION.is_match(value)
}

struct Output {
    stdout: String,
    stderr: String,
    exit_code: Option<i32>,
}

impl Output {
    fn merged(&self) -> String {
        [&self.stdout, &self.stderr]
            .into_iter()
            .filter(|text| !text.trim().is_empty())
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .into()
    }
}

#[cfg(windows)]
pub(crate) async fn run_mcp_setup(
    path: &Path,
    arguments: &[&str],
    env: &Environment,
    timeout: Duration,
) -> Result<Value, String> {
    let output = run(path, arguments, env, timeout).await?;
    Ok(json!({"stdout":output.stdout,"stderr":output.stderr,"exitCode":output.exit_code}))
}

async fn run(
    path: &Path,
    arguments: &[&str],
    env: &Environment,
    timeout: Duration,
) -> Result<Output, String> {
    let mut command = Command::new(path);
    command
        .args(arguments)
        .env_clear()
        .envs(env.values())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    let mut child = command.spawn().map_err(|error| error.to_string())?;
    #[cfg(windows)]
    let _job = child.raw_handle().and_then(|handle| {
        netcatty_windows_webview::processes::ProcessJob::attach(handle as isize).ok()
    });
    let stdout = child
        .stdout
        .take()
        .ok_or("Command standard output is unavailable")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("Command standard error is unavailable")?;
    let output = tokio::time::timeout(timeout, async {
        tokio::try_join!(child.wait(), read_output(stdout), read_output(stderr))
    })
    .await
    .map_err(|_| format!("Command timed out after {}ms", timeout.as_millis()))?
    .map_err(|error| error.to_string())?;
    Ok(Output {
        stdout: output.1,
        stderr: output.2,
        exit_code: output.0.code(),
    })
}

async fn read_output(mut stream: impl AsyncRead + Unpin) -> io::Result<String> {
    let mut buffer = [0u8; 8192];
    let mut output = Vec::new();
    loop {
        let count = stream.read(&mut buffer).await?;
        if count == 0 {
            break;
        }
        let remaining = OUTPUT_LIMIT.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..count.min(remaining)]);
    }
    Ok(strip_ansi(&String::from_utf8_lossy(&output)))
}

fn strip_ansi(text: &str) -> String {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b(?:\[[0-?]*[ -/]*[@-~]|\][^\x07\x1b]*(?:\x07|\x1b\\)|[@-Z\\-_])").unwrap()
    });
    ANSI.replace_all(text, "").into_owned()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lists_cursor_login_models_and_uses_the_catalog_cache() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("Cursor Agent.cmd");
        std::fs::write(
            &path,
            concat!(
                "@echo off\r\n",
                "if defined CURSOR_API_KEY exit /b 8\r\n",
                "if \"%~1 %~2 %~3\"==\"status --format json\" (\r\n",
                "  echo {\"status\":\"authenticated\",\"userInfo\":{\"email\":\"fixture@example.net\"}}\r\n",
                "  exit /b 1\r\n",
                ")\r\n",
                "if not \"%~1\"==\"models\" exit /b 9\r\n",
                "echo Available models\r\n",
                "echo auto - Auto\r\n",
                "echo composer-2.5 - Composer  2.5 ^(current, default^)\r\n",
                "echo composer-2.5 - Duplicate\r\n",
            ),
        )
        .unwrap();
        let cli = HashMap::from([
            ("NETCATTY_CURSOR_AUTH_MODE".into(), "cli-login".into()),
            (
                "NETCATTY_CURSOR_CLI_BIN".into(),
                path.to_str().unwrap().into(),
            ),
            ("CURSOR_API_KEY".into(), "fixture-only".into()),
        ]);
        let models = |cache_only| Request::SdkModels {
            sdk_backend: "cursor".into(),
            agent_command: None,
            agent_env: Some(cli.clone()),
            force: None,
            cache_only: Some(cache_only),
        };
        let version = env!("CARGO_PKG_VERSION");
        let status = request(
            Request::Resolve {
                command: "cursor".into(),
                custom_path: Some(path.to_str().unwrap().into()),
                api_key_present: Some(true),
            },
            version,
        )
        .await
        .unwrap();
        assert_eq!(status["cliLoginOk"], true);
        assert_eq!(status["cliEmail"], "fixture@example.net");
        assert_eq!(status["authSource"], "settings");
        assert_eq!(
            request(models(false), version).await.unwrap(),
            json!({
                "ok":true, "currentModelId":"composer-2.5",
                "models":[{"id":"auto","name":"Auto"},{"id":"composer-2.5","name":"Composer 2.5"}]
            })
        );
        std::fs::remove_file(path).unwrap();
        assert_eq!(
            request(models(true), version).await.unwrap()["currentModelId"],
            "composer-2.5"
        );
    }

    #[tokio::test]
    async fn resolves_windows_shim_and_reads_codex_status_from_the_selected_home() {
        let version = env!("CARGO_PKG_VERSION");
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("验收 CLI.cmd");
        std::fs::write(
            &path,
            concat!(
                "@echo off\r\n",
                "if \"%~1\"==\"--version\" (echo codex-cli 1.2.3&exit /b 0)\r\n",
                "if \"%~1 %~2\"==\"login status\" (echo Not logged in&exit /b 1)\r\n",
                "exit /b 9\r\n"
            ),
        )
        .unwrap();
        std::fs::write(
            directory.path().join("config.toml"),
            concat!(
                "model_provider = \"fixture\"\r\nmodel = \"fixture-model\"\r\n",
                "[model_providers.fixture]\r\nname = \"Fixture #1\" # label\r\n",
                "base_url = \"https://example.org/v1\"\r\napi_key = \"synthetic-secret\"\r\n",
            ),
        )
        .unwrap();
        let input = path.with_extension("").to_str().unwrap().to_owned();
        let resolved = request(
            Request::Resolve {
                command: "codex".into(),
                custom_path: Some(input),
                api_key_present: None,
            },
            version,
        )
        .await
        .unwrap();
        assert_eq!(
            resolved,
            json!({"path":path,"binPath":path,"version":"codex-cli 1.2.3","available":true,"installed":true})
        );
        let opts = [(
            "CODEX_HOME".into(),
            directory.path().to_str().unwrap().into(),
        )]
        .into_iter()
        .collect();
        let status = request(
            Request::CodexStatus {
                codex_path: Some(path.to_str().unwrap().into()),
                agent_env: Some(opts),
            },
            version,
        )
        .await
        .unwrap();
        assert_eq!(status["state"], "connected_custom_config");
        assert_eq!(status["rawOutput"], "Not logged in");
        assert_eq!(status["exitCode"], 1);
        assert_eq!(status["customConfig"]["displayName"], "Fixture #1");
        assert_eq!(status["customConfig"]["model"], "fixture-model");
        assert_eq!(status["customConfig"]["hasHardcodedApiKey"], true);
        assert!(!status.to_string().contains("synthetic-secret"));
        let missing = request(
            Request::Resolve {
                command: "codex".into(),
                custom_path: Some(
                    directory
                        .path()
                        .join("missing.exe")
                        .to_str()
                        .unwrap()
                        .into(),
                ),
                api_key_present: None,
            },
            version,
        )
        .await
        .unwrap();
        assert_eq!(missing, unavailable());
    }
}
