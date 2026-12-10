use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    process::Stdio,
    sync::{Arc, LazyLock, Mutex},
    time::Duration,
};

use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    process::Command,
};
use tokio_util::sync::CancellationToken;

use super::{
    CODEX_STATUS_TIMEOUT, codex_status, environment::Environment, resolve_selected, run, strip_ansi,
};

const OUTPUT_BYTES: usize = 64 * 1024;

#[derive(Default)]
pub struct Logins(Arc<Mutex<VecDeque<Login>>>);

struct Login {
    id: String,
    path: PathBuf,
    home: Option<PathBuf>,
    state: &'static str,
    output: String,
    url: Option<url::Url>,
    error: Option<String>,
    exit_code: Option<i32>,
    cancel: CancellationToken,
}

impl Login {
    fn response(&self) -> Value {
        json!({"sessionId": self.id, "codexPath": self.path, "state": self.state,
            "output": self.output, "url": self.url.as_ref().map(url::Url::as_str),
            "error": self.error, "exitCode": self.exit_code})
    }

    fn append(&mut self, text: &str) {
        static URLS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"https?://[^\s]+").unwrap());
        self.output.push_str(text);
        self.output = strip_ansi(&self.output);
        if self.url.is_none() {
            // Wait for a delimiter so a pipe split cannot publish part of an OAuth URL.
            self.url = URLS
                .find_iter(&self.output)
                .filter(|value| value.end() != self.output.len())
                .filter_map(|value| {
                    url::Url::parse(
                        value
                            .as_str()
                            .trim_end_matches([')', ',', '.', ';', '!', '?']),
                    )
                    .ok()
                })
                .find(|url| {
                    url.host_str().is_some_and(|host| {
                        !matches!(host, "localhost" | "127.0.0.1" | "[::1]")
                            && !host.ends_with(".localhost")
                    })
                });
        }
        if self.output.len() > OUTPUT_BYTES {
            let boundary = self
                .output
                .ceil_char_boundary(self.output.len() - OUTPUT_BYTES);
            self.output.drain(..boundary);
        }
    }
}

impl Logins {
    pub(crate) fn cancel_all(&self) {
        let mut sessions = self.0.lock().unwrap();
        for session in sessions
            .iter_mut()
            .filter(|session| session.state == "running")
        {
            session.state = "cancelled";
            session.cancel.cancel();
        }
    }
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct Inputs {
    codex_path: Option<String>,
    agent_env: Option<HashMap<String, String>>,
    session_id: Option<String>,
}

#[tauri::command]
pub async fn codex_login(window: WebviewWindow, operation: String, input: Inputs) -> Value {
    match request(window, &operation, input).await {
        Ok(value) => value,
        Err(error) => json!({"ok": false, "error": error}),
    }
}

async fn request(window: WebviewWindow, operation: &str, input: Inputs) -> Result<Value, String> {
    if !matches!(window.label(), "main" | "settings") {
        return Err("Unauthorized IPC sender".into());
    }
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let state = window.state::<Logins>();
    if matches!(operation, "get" | "cancel") {
        let mut sessions = state.0.lock().map_err(|error| error.to_string())?;
        let session = sessions
            .iter_mut()
            .find(|session| Some(session.id.as_str()) == input.session_id.as_deref());
        return match (operation, session) {
            ("cancel", Some(session)) => {
                session.state = "cancelled";
                session.error = None;
                session.cancel.cancel();
                Ok(json!({"ok": true, "found": true, "session": session.response()}))
            }
            ("cancel", None) => Ok(json!({"ok": true, "found": false})),
            (_, Some(session)) => Ok(json!({"ok": true, "session": session.response()})),
            (_, None) => Err("Codex login session not found".into()),
        };
    }
    let env = tokio::task::spawn_blocking(Environment::read)
        .await
        .map_err(|error| error.to_string())?;
    let path = resolve_selected(&env, "codex", input.codex_path.as_deref()).ok_or_else(|| {
        input
            .codex_path
            .as_ref()
            .filter(|path| !path.trim().is_empty())
            .map_or_else(
                || "Codex CLI not found".into(),
                |path| format!("Codex CLI path not found: {}", path.trim()),
            )
    })?;
    let child_env = env.with_status_homes(input.agent_env.as_ref());
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    match operation {
        "start" => start(&state, path, child_env),
        "logout" => {
            let logout = run(&path, &["logout"], &child_env, CODEX_STATUS_TIMEOUT).await?;
            let status = run(
                &path,
                &["login", "status"],
                &child_env,
                CODEX_STATUS_TIMEOUT,
            )
            .await?;
            let output = status.merged();
            let state = codex_status::normalize_state(&output);
            Ok(
                json!({"ok": true, "state": state, "isConnected": state.starts_with("connected_"),
                "rawOutput": output, "logoutOutput": logout.merged()}),
            )
        }
        _ => Err("Unknown Codex login operation".into()),
    }
}

fn start(state: &Logins, path: PathBuf, env: Environment) -> Result<Value, String> {
    let home = env.config_directory("CODEX_HOME", ".codex");
    let mut sessions = state.0.lock().map_err(|error| error.to_string())?;
    if let Some(existing) = sessions.iter().find(|session| session.state == "running") {
        if existing.path != path {
            return Err("A Codex login is already running for a different CLI path.".into());
        }
        if existing.home != home {
            return Err("A Codex login is already running for a different credential home.".into());
        }
        return Ok(json!({"ok": true, "session": existing.response()}));
    }
    let mut child = Command::new(&path)
        .arg("login")
        .env_clear()
        .envs(env.values())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .creation_flags(0x0800_0000)
        .spawn()
        .map_err(|error| error.to_string())?;
    let process = child
        .raw_handle()
        .ok_or("The Codex login process exited before it started")?;
    let job = netcatty_windows_webview::processes::ProcessJob::attach(process as isize)
        .map_err(|error| error.to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or("Command standard output is unavailable")?;
    let stderr = child
        .stderr
        .take()
        .ok_or("Command standard error is unavailable")?;
    let id = format!("codex_login_{}", uuid::Uuid::new_v4());
    let cancel = CancellationToken::new();
    let session = Login {
        id: id.clone(),
        path,
        home,
        state: "running",
        output: String::new(),
        url: None,
        error: None,
        exit_code: None,
        cancel: cancel.clone(),
    };
    let response = session.response();
    sessions.push_back(session);
    while sessions.len() > 9 {
        sessions.pop_front();
    }
    let state = state.0.clone();
    tauri::async_runtime::spawn(async move {
        let copy = async {
            let (exit, _, _) = tokio::join!(
                child.wait(),
                stream(stdout, &state, &id),
                stream(stderr, &state, &id)
            );
            exit
        };
        let result = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = copy => Some(result),
        };
        drop(job);
        if result.is_none() {
            let _ = tokio::time::timeout(Duration::from_secs(3), child.wait()).await;
        }
        if let Some(session) = state
            .lock()
            .unwrap()
            .iter_mut()
            .find(|session| session.id == id)
        {
            session.append("\n");
            if let Some(result) = result {
                match result {
                    Ok(status) => {
                        session.exit_code = status.code();
                        if session.state == "running" {
                            if status.success() {
                                session.state = "success";
                            } else {
                                session.state = "error";
                                let code = status
                                    .code()
                                    .map_or_else(|| "unknown".into(), |code| code.to_string());
                                session.error =
                                    Some(format!("Codex login exited with code {code}"));
                            }
                        }
                    }
                    Err(error) if session.state == "running" => {
                        session.state = "error";
                        session.error =
                            Some(format!("[codex] Failed to start login flow: {error}"));
                    }
                    Err(_) => {}
                }
            }
        }
    });
    Ok(json!({"ok": true, "session": response}))
}

async fn stream(mut reader: impl AsyncRead + Unpin, sessions: &Mutex<VecDeque<Login>>, id: &str) {
    let mut decoder = encoding_rs::UTF_8.new_decoder_without_bom_handling();
    let mut bytes = [0u8; 8192];
    while let Ok(size) = reader.read(&mut bytes).await {
        let mut decoded = String::with_capacity(3 * size + 8);
        let _ = decoder.decode_to_string(&bytes[..size], &mut decoded, size == 0);
        if !decoded.is_empty()
            && let Some(session) = sessions
                .lock()
                .unwrap()
                .iter_mut()
                .find(|session| session.id == id)
        {
            session.append(&decoded);
        }
        if size == 0 {
            break;
        }
    }
}
