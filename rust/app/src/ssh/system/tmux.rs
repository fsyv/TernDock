mod rows;

use std::{
    collections::HashSet,
    sync::LazyLock,
    time::{Duration, Instant},
};

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::{process::Command, sync::Mutex};

use super::{MIB, Output, Target, exec, run_process, sh};

const DETECT: &str = r#"
uid=$(id -u 2>/dev/null || printf '0')
printf '__TMUX_BIN__=%s\n' "$(command -v tmux 2>/dev/null || which tmux 2>/dev/null || true)"
printf '__TMUX_VERSION__=%s\n' "$(tmux -V 2>/dev/null || true)"
for d in "${TMUX_TMPDIR:-/tmp}/tmux-$uid" "/tmp/tmux-$uid"; do
    [ -d "$d" ] || continue
    for s in "$d"/*; do
        if [ -S "$s" ]; then printf '__SOCKET__=%s\n' "$s"; fi
    done
done
"#;

const DETECT_WINDOWS: &str = r#"
$tool = Get-Command tmux -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
if ($tool) {
    Write-Output ('__TMUX_BIN__=' + $tool.Source)
    Write-Output ('__TMUX_VERSION__=' + (& $tool.Source -V | Select-Object -First 1))
}
"#;

const WINDOWS_FORMAT: &str =
    "#{window_index}\t#{window_name}\t#{window_panes}\t#{window_active}\t#{window_layout}";
const PANES_FORMAT: &str = "#{pane_index}\t#{pane_title}\t#{pane_current_command}\t#{pane_active}\t#{pane_pid}\t#{pane_width}\t#{pane_height}";
const CLIENTS_FORMAT: &str = "#{client_name}\t#{client_tty}\t#{client_activity}\t#{client_session}";

#[derive(Deserialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Request {
    Sessions,
    Create {
        name: String,
        command: Option<String>,
    },
    Windows {
        session_name: String,
    },
    Panes {
        session_name: String,
        window_index: u32,
    },
    Clients {
        session_name: Option<String>,
    },
    AttachCommand {
        session_name: String,
        window_index: Option<u32>,
    },
    Manage {
        #[serde(flatten)]
        action: Action,
    },
}

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum Action {
    KillSession {
        session_name: String,
    },
    RenameSession {
        session_name: String,
        new_name: String,
    },
    DetachSession {
        session_name: String,
    },
    CreateWindow {
        session_name: String,
        window_name: Option<String>,
    },
    KillWindow {
        session_name: String,
        window_index: u32,
    },
    RenameWindow {
        session_name: String,
        window_index: u32,
        new_name: String,
    },
    KillPane {
        session_name: String,
        window_index: u32,
        pane_index: u32,
    },
    SplitPane {
        session_name: String,
        window_index: u32,
        pane_index: Option<u32>,
        direction: String,
    },
    SendKeys {
        session_name: String,
        window_index: u32,
        pane_index: u32,
        keys: String,
        enter: Option<bool>,
    },
    SelectWindow {
        session_name: String,
        window_index: u32,
    },
    KillServer,
}

#[derive(Default)]
pub(crate) struct TmuxCache(Mutex<Option<Environment>>);

struct Environment {
    binary: String,
    version: String,
    major: u32,
    minor: u32,
    sockets: Vec<String>,
    preferred_socket: Option<String>,
    login_shell: bool,
    detected_at: Instant,
}

impl Environment {
    fn parse(text: &str, login_shell: bool, previous: Option<&Self>) -> Self {
        static VERSION: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"(?i)tmux\s+(\d+)\.(\d+)[a-z0-9]*").unwrap());
        let mut env = Self {
            binary: String::new(),
            version: String::new(),
            major: 0,
            minor: 0,
            sockets: Vec::new(),
            preferred_socket: previous.and_then(|env| env.preferred_socket.clone()),
            login_shell,
            detected_at: Instant::now(),
        };
        let mut sockets = HashSet::new();
        for line in text.lines().map(str::trim) {
            if let Some(value) = line.strip_prefix("__TMUX_BIN__=") {
                env.binary = value.trim().into();
            } else if let Some(value) = line.strip_prefix("__TMUX_VERSION__=") {
                if let Some(parts) = VERSION.captures(value) {
                    env.version = parts[0].into();
                    env.major = parts[1].parse().unwrap_or_default();
                    env.minor = parts[2].parse().unwrap_or_default();
                } else {
                    env.version = value.trim().into();
                }
            } else if let Some(value) = line.strip_prefix("__SOCKET__=") {
                let value = value.trim();
                if !value.is_empty() && sockets.insert(value) {
                    env.sockets.push(value.into());
                }
            }
        }
        env
    }

    fn socket_order(&self) -> Vec<Option<String>> {
        let mut sockets = Vec::new();
        if let Some(socket) = &self.preferred_socket {
            sockets.push(Some(socket.clone()));
        }
        sockets.push(None);
        sockets.extend(
            self.sockets
                .iter()
                .filter(|socket| Some(*socket) != self.preferred_socket.as_ref())
                .cloned()
                .map(Some),
        );
        sockets
    }

    fn session_format(&self) -> Option<String> {
        if self.major < 2 {
            return None;
        }
        let mut format = "#{session_name}\t#{session_windows}\t#{session_attached}".to_owned();
        if (self.major, self.minor) >= (2, 1) {
            format.push_str("\t#{session_created}\t#{session_activity}");
        }
        if (self.major, self.minor) >= (3, 2) {
            format.push_str("\t#{session_group}");
        }
        Some(format)
    }

    fn argv(&self, socket: Option<&str>, args: &[String]) -> Vec<String> {
        // tmux's ASCII output mode replaces both Unicode and format delimiters.
        let mut argv = vec![self.binary.clone(), "-u".into()];
        if let Some(socket) = socket {
            argv.extend(arguments(["-S", socket]));
        }
        argv.extend(args.iter().map(|value| {
            // tmux parses a trailing semicolon after the shell has passed argv.
            value
                .strip_suffix(';')
                .map_or_else(|| value.clone(), |prefix| format!("{prefix}\\;"))
        }));
        argv
    }

    async fn execute(&self, target: &Target, argv: &[String]) -> Result<Output, String> {
        if matches!(target, Target::Local(_)) && !self.login_shell {
            let mut command = Command::new(&argv[0]);
            command.args(&argv[1..]);
            return run_process(command, Duration::from_secs(8), 10 * MIB, None).await;
        }
        let script = format!("exec {}", shell_argv(argv));
        let command = if self.login_shell {
            login_shell(&script)
        } else {
            sh(&script)
        };
        target.run(command, 8, 10 * MIB, None).await
    }
}

fn arguments<const SIZE: usize>(words: [&str; SIZE]) -> Vec<String> {
    words.map(str::to_owned).into()
}

fn shell_argv(argv: &[String]) -> String {
    argv.iter()
        .map(|word| {
            if !word.is_empty()
                && word
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"_/-+.".contains(&byte))
            {
                word.clone()
            } else {
                exec::quote_path(word, false)
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn login_shell(script: &str) -> String {
    format!("bash -lc {}", exec::quote_path(script, false))
}

async fn discover(target: &Target, cached: Option<&Environment>) -> Result<Environment, String> {
    let script = if target.is_windows() {
        DETECT_WINDOWS.into()
    } else {
        sh(DETECT)
    };
    let mut env = match target.run(script, 8, MIB, None).await {
        Ok(result) => Environment::parse(&rows::strip_ansi(&result.stdout), false, cached),
        Err(error) => return Err(error),
    };
    if env.binary.is_empty()
        && !target.is_windows()
        && let Ok(result) = target.run(login_shell(DETECT), 8, MIB, None).await
    {
        env = Environment::parse(&rows::strip_ansi(&result.stdout), true, cached);
    }
    if env.binary.is_empty() {
        return Err("tmux was not found on this host".into());
    }
    Ok(env)
}

fn command_text(output: &Output) -> String {
    rows::strip_ansi(&format!(
        "{}\n{}",
        output.stderr.trim(),
        output.stdout.trim()
    ))
    .trim()
    .into()
}

fn no_server(output: &Output, text: &str) -> bool {
    let text = text.to_ascii_lowercase();
    output.code == Some(1)
        && (text.contains("no server running")
            || (text.contains("error connecting to") && text.contains("no such file or directory")))
}

fn brief(text: &str, limit: usize) -> String {
    text.chars().take(limit).collect()
}

async fn query(
    target: &Target,
    env: &mut Environment,
    label: &str,
    variants: &[Vec<String>],
    mut parse: impl FnMut(usize, &str) -> Option<Value>,
) -> Value {
    let sockets = env.socket_order();
    let mut last_output = String::new();
    let mut last_error = format!("Cannot list tmux {label}");
    let mut tried = Vec::new();
    let mut last_no_server = false;
    for socket in &sockets {
        for (variant, args) in variants.iter().enumerate() {
            let argv = env.argv(socket.as_deref(), args);
            tried.push(shell_argv(&argv));
            let output = match env.execute(target, &argv).await {
                Ok(output) => output,
                Err(error) => {
                    return json!({"success": false, "error": error});
                }
            };
            let text = command_text(&output);
            if !text.is_empty() {
                last_output = brief(&text, 500);
                last_no_server = no_server(&output, &text);
            }
            if no_server(&output, &text) {
                break;
            }
            if output.succeeded()
                && let Some(response) = parse(variant, &text)
            {
                env.preferred_socket = socket.clone();
                return response;
            }
            if !text.is_empty() {
                last_error = brief(&text, 240);
            }
        }
    }
    if label == "sessions" {
        if last_no_server {
            return json!({"success": true, "sessions": [], "tmuxVersion": env.version});
        }
        return json!({"success": false, "error": format!("Cannot list tmux sessions ({}; bin={}; last={})", env.version, env.binary, last_error), "tmuxVersion": env.version});
    }
    let tried = &tried[tried.len().saturating_sub(8)..];
    json!({"success": false, "error": last_error, "debug": {"lastOutput": last_output, "tried": tried, "sockets": sockets}})
}

async fn run(target: &Target, env: &mut Environment, args: &[String]) -> Result<Output, String> {
    let mut last = "tmux command failed".to_owned();
    for socket in env.socket_order() {
        let output = env
            .execute(target, &env.argv(socket.as_deref(), args))
            .await?;
        if output.succeeded() {
            env.preferred_socket = socket;
            return Ok(output);
        }
        let text = command_text(&output);
        last = if text.is_empty() {
            output.error("tmux command failed")
        } else {
            text.clone()
        };
        if !no_server(&output, &text) {
            break;
        }
    }
    Err(last)
}

fn tmux_target(name: &str, window: Option<u32>, pane: Option<u32>) -> Result<String, String> {
    if name.trim().is_empty() || name.contains('\0') {
        return Err("Missing tmux session name".into());
    }
    Ok(match (window, pane) {
        (Some(window), Some(pane)) => format!("{name}:{window}.{pane}"),
        (Some(window), None) => format!("{name}:{window}"),
        _ => name.into(),
    })
}

fn new_name(name: &str) -> Result<String, String> {
    let name = brief(name.trim(), 64);
    if name.is_empty() || name.contains('\0') {
        return Err("Invalid tmux name".into());
    }
    Ok(name)
}

fn key_argument(keys: &str) -> Result<String, String> {
    if keys.contains('\0') {
        return Err("Invalid tmux key text".into());
    }
    Ok(keys.into())
}

fn action_arguments(action: Action) -> Result<Vec<String>, String> {
    let args = match action {
        Action::KillSession { session_name } => arguments([
            "kill-session",
            "-t",
            &tmux_target(&session_name, None, None)?,
        ]),
        Action::RenameSession {
            session_name,
            new_name: name,
        } => arguments([
            "rename-session",
            "-t",
            &tmux_target(&session_name, None, None)?,
            "--",
            &new_name(&name)?,
        ]),
        Action::DetachSession { session_name } => arguments([
            "detach-client",
            "-s",
            &tmux_target(&session_name, None, None)?,
        ]),
        Action::CreateWindow {
            session_name,
            window_name,
        } => {
            let mut args =
                arguments(["new-window", "-t", &tmux_target(&session_name, None, None)?]);
            if let Some(name) = window_name.filter(|name| !name.trim().is_empty()) {
                args.extend(arguments(["-n", &new_name(&name)?]));
            }
            args
        }
        Action::KillWindow {
            session_name,
            window_index,
        } => arguments([
            "kill-window",
            "-t",
            &tmux_target(&session_name, Some(window_index), None)?,
        ]),
        Action::RenameWindow {
            session_name,
            window_index,
            new_name: name,
        } => arguments([
            "rename-window",
            "-t",
            &tmux_target(&session_name, Some(window_index), None)?,
            "--",
            &new_name(&name)?,
        ]),
        Action::KillPane {
            session_name,
            window_index,
            pane_index,
        } => arguments([
            "kill-pane",
            "-t",
            &tmux_target(&session_name, Some(window_index), Some(pane_index))?,
        ]),
        Action::SplitPane {
            session_name,
            window_index,
            pane_index,
            direction,
        } => arguments([
            "split-window",
            "-t",
            &tmux_target(&session_name, Some(window_index), pane_index)?,
            if direction == "vertical" { "-v" } else { "-h" },
        ]),
        Action::SendKeys {
            session_name,
            window_index,
            pane_index,
            keys,
            enter,
        } => {
            let mut args = arguments([
                "send-keys",
                "-t",
                &tmux_target(&session_name, Some(window_index), Some(pane_index))?,
                "--",
                &key_argument(&keys)?,
            ]);
            if enter != Some(false) {
                args.push("C-m".into());
            }
            args
        }
        Action::SelectWindow {
            session_name,
            window_index,
        } => arguments([
            "select-window",
            "-t",
            &tmux_target(&session_name, Some(window_index), None)?,
        ]),
        Action::KillServer => arguments(["kill-server"]),
    };
    Ok(args)
}

pub(super) async fn operate(target: &Target, request: Request) -> Result<Value, String> {
    let cache = match target {
        Target::Local(cache) => cache,
        Target::Ssh(session) => &session.tmux,
    };
    let mut state = cache.0.lock().await;
    if matches!(
        request,
        Request::Sessions | Request::Windows { .. } | Request::Panes { .. }
    ) || state
        .as_ref()
        .is_none_or(|env| env.detected_at.elapsed() >= Duration::from_secs(60))
    {
        *state = Some(discover(target, state.as_ref()).await?);
    }
    let env = state.as_mut().unwrap();
    match request {
        Request::Sessions => {
            let mut variants = vec![arguments(["list-sessions"])];
            if let Some(format) = env.session_format() {
                variants.push(arguments(["list-sessions", "-F", &format]));
            }
            variants.push(arguments(["list-sessions", "-F", "#{session_name}"]));
            let version = env.version.clone();
            Ok(
                query(target, env, "sessions", &variants, |variant, output| {
                    let data = rows::sessions(output, variant == variants.len() - 1);
                    (!data.is_empty())
                        .then(|| json!({"success": true, "sessions": data, "tmuxVersion": version}))
                })
                .await,
            )
        }
        Request::Create { name, command } => {
            let name = new_name(&name)?;
            run(target, env, &arguments(["new-session", "-d", "-s", &name])).await?;
            if let Some(command) = command
                .as_deref()
                .map(str::trim)
                .filter(|command| !command.is_empty())
            {
                run(
                    target,
                    env,
                    &arguments([
                        "send-keys",
                        "-t",
                        &name,
                        "--",
                        &key_argument(command)?,
                        "C-m",
                    ]),
                )
                .await?;
            }
            Ok(json!({"success": true, "name": name}))
        }
        Request::Windows { session_name } => {
            let name = tmux_target(session_name.trim(), None, None)?;
            let exact = format!("={name}");
            let all = format!("#{{session_name}}\t{WINDOWS_FORMAT}");
            let variants = [
                arguments(["list-windows", "-t", &name, "-F", WINDOWS_FORMAT]),
                arguments(["list-windows", "-t", &name]),
                arguments(["list-windows", "-t", &exact, "-F", WINDOWS_FORMAT]),
                arguments(["list-windows", "-t", &exact]),
                arguments(["list-windows", "-a", "-F", &all]),
                arguments(["list-windows", "-a"]),
            ];
            Ok(query(target, env, "windows", &variants, |variant, output| {
                let data = rows::windows(output, (variant >= 4).then_some(name.as_str()));
                (!data.is_empty()).then(|| json!({"success": true, "windows": data}))
            })
            .await)
        }
        Request::Panes {
            session_name,
            window_index,
        } => {
            let reference = tmux_target(session_name.trim(), Some(window_index), None)?;
            let variants = [
                arguments(["list-panes", "-t", &reference, "-F", PANES_FORMAT]),
                arguments(["list-panes", "-t", &reference]),
            ];
            Ok(query(target, env, "panes", &variants, |_, output| {
                let data = rows::panes(output);
                (!data.is_empty()).then(|| json!({"success": true, "panes": data}))
            })
            .await)
        }
        Request::Clients { session_name } => {
            let result = run(
                target,
                env,
                &arguments(["list-clients", "-F", CLIENTS_FORMAT]),
            )
            .await?;
            let output = command_text(&result);
            Ok(
                json!({"success": true, "clients": rows::clients(&output, session_name.as_deref().filter(|name| !name.is_empty()))}),
            )
        }
        Request::AttachCommand {
            session_name,
            window_index,
        } => {
            let destination = tmux_target(&session_name, window_index, None)?;
            let argv = env.argv(
                env.preferred_socket.as_deref(),
                &arguments(["attach", "-t", &destination]),
            );
            let attach = format!("exec {}", shell_argv(&argv));
            let attach = if env.login_shell {
                format!("exec {}", login_shell(&attach))
            } else {
                attach
            };
            Ok(
                json!({ "success": true, "command": format!("printf '\\033[H\\033[2J\\033[3J'; {attach}") }),
            )
        }
        Request::Manage { action } => {
            let args = action_arguments(action)?;
            run(target, env, &args).await?;
            Ok(json!({"success": true}))
        }
    }
}
