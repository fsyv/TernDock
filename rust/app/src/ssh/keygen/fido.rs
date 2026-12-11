use std::collections::HashMap;
use std::io::{self, BufRead as _, Read as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{Emitter, Manager, WebviewWindow};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::Options;
use crate::{app_lock::AppLock, temp_dirs::TempDirs};

const HELPER: &str = "netcatty-fido-askpass.exe";
const LEASE: &str = "NETCATTY_FIDO_ASKPASS_LEASE";
const REQUEST: &str = "netcatty:fido-prompt-request";
const CANCELLED: &str = "netcatty:fido-prompt-cancelled";
const LIMIT: u64 = 4096;
const TIMEOUT: Duration = Duration::from_secs(180);
const HANDSHAKE: Duration = Duration::from_secs(5);

pub(in crate::ssh) type Answer = Option<Zeroizing<String>>;

#[derive(Default)]
pub(crate) struct Prompts {
    pending: Mutex<HashMap<Uuid, Pending>>,
    active: Mutex<HashMap<Uuid, (String, CancellationToken)>>,
}

impl Prompts {
    pub(crate) fn cancel_window(&self, label: &str) {
        for (window, cancel) in self.active.lock().unwrap().values() {
            if window == label {
                cancel.cancel();
            }
        }
    }

    pub(crate) fn cancel_all(&self) {
        for (_, cancel) in self.active.lock().unwrap().values() {
            cancel.cancel();
        }
    }
}

pub(in crate::ssh) struct Operation<'a> {
    prompts: &'a Prompts,
    id: Uuid,
    pub(in crate::ssh) cancel: CancellationToken,
}

impl<'a> Operation<'a> {
    pub(in crate::ssh) fn start(prompts: &'a Prompts, window: &WebviewWindow) -> Self {
        let id = Uuid::new_v4();
        let cancel = CancellationToken::new();
        prompts
            .active
            .lock()
            .unwrap()
            .insert(id, (window.label().into(), cancel.clone()));
        Self {
            prompts,
            id,
            cancel,
        }
    }
}

impl Drop for Operation<'_> {
    fn drop(&mut self) {
        self.prompts.active.lock().unwrap().remove(&self.id);
    }
}

struct Pending {
    window: String,
    answer: oneshot::Sender<Answer>,
}

pub(in crate::ssh) struct Prompt<'a> {
    state: &'a Prompts,
    window: &'a WebviewWindow,
    id: Uuid,
}

impl Drop for Prompt<'_> {
    fn drop(&mut self) {
        if self
            .state
            .pending
            .lock()
            .unwrap()
            .remove(&self.id)
            .is_some()
        {
            let _ = self.window.emit_to(
                self.window.label(),
                CANCELLED,
                json!({
                    "requestId": self.id, "reason": "lease-released",
                }),
            );
        }
    }
}

#[derive(Default)]
pub(in crate::ssh) struct PromptView<'a> {
    pub kind: &'a str,
    pub message: &'a str,
    pub key_name: &'a str,
    pub notification: bool,
    pub recovery: Option<&'a str>,
    pub allow_password_fallback: bool,
}

pub(in crate::ssh) fn prompt<'a>(
    prompts: &'a Prompts,
    window: &'a WebviewWindow,
    view: PromptView<'_>,
) -> io::Result<(Prompt<'a>, oneshot::Receiver<Answer>)> {
    window
        .state::<AppLock>()
        .require_unlocked()
        .map_err(io::Error::other)?;
    let id = Uuid::new_v4();
    let (answer, received) = oneshot::channel();
    prompts.pending.lock().unwrap().insert(
        id,
        Pending {
            window: window.label().into(),
            answer,
        },
    );
    let lease = Prompt {
        state: prompts,
        window,
        id,
    };
    window
        .emit_to(
            window.label(),
            REQUEST,
            json!({
                "requestId": id, "kind": view.kind, "message": view.message, "title": "",
                "keyName": view.key_name, "notificationOnly": view.notification,
                "allowPasswordFallback": view.allow_password_fallback, "reason": view.recovery,
            }),
        )
        .map_err(io::Error::other)?;
    Ok((lease, received))
}

#[tauri::command]
pub(crate) fn respond_fido_prompt(
    window: WebviewWindow,
    request_id: String,
    response: Option<String>,
    cancelled: bool,
) -> Result<Value, String> {
    window.state::<AppLock>().require_unlocked()?;
    let Ok(request_id) = request_id.parse::<Uuid>() else {
        return Ok(json!({ "success": false, "error": "Request not found" }));
    };
    let prompts = window.state::<Prompts>();
    let mut pending = prompts.pending.lock().unwrap();
    let request = match pending.get(&request_id) {
        Some(request) if request.window == window.label() => pending.remove(&request_id),
        Some(_) => return Ok(json!({ "success": false, "error": "Wrong sender" })),
        None => return Ok(json!({ "success": false, "error": "Request not found" })),
    };
    if let Some(request) = request {
        let response = Zeroizing::new(response.unwrap_or_default());
        let allowed =
            !cancelled && response.len() <= 1024 && !response.contains(['\0', '\r', '\n']);
        let _ = request.answer.send(allowed.then_some(response));
    }
    Ok(json!({ "success": true }))
}

#[derive(Deserialize, Serialize)]
struct Challenge {
    lease: Uuid,
    prompt: String,
    mode: String,
}

fn pipe_name(lease: Uuid) -> String {
    format!(r"\\.\pipe\netcatty-fido-{lease}")
}

fn classify(challenge: &Challenge) -> &'static str {
    match challenge.mode.as_str() {
        "none" => return "touch",
        "confirm" => return "confirm",
        _ => {}
    }
    classify_askpass_prompt(&challenge.prompt)
}

fn classify_askpass_prompt(prompt: &str) -> &'static str {
    static HAS_PIN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?-u:\b)pin(?-u:\b)|密码|密碼|口令").expect("static PIN expression")
    });
    static HAS_TOUCH: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"user presence|(?:touch|tap) (?:your |the )?(?:security )?key|请触摸|請觸摸|请轻触",
        )
        .expect("static touch expression")
    });
    let text = prompt.to_lowercase();
    if !HAS_PIN.is_match(&text) && HAS_TOUCH.is_match(&text) {
        "touch"
    } else {
        "pin"
    }
}

async fn read_challenge(pipe: &mut NamedPipeServer, lease: Uuid) -> Option<Challenge> {
    let mut line = String::new();
    let mut stream = BufReader::new(pipe).take(LIMIT);
    tokio::time::timeout(HANDSHAKE, stream.read_line(&mut line))
        .await
        .ok()?
        .ok()?;
    let challenge: Challenge = serde_json::from_str(&line).ok()?;
    (challenge.lease == lease).then_some(challenge)
}

async fn answer(pipe: &mut NamedPipeServer, reply: Option<&str>) -> io::Result<()> {
    match reply {
        Some(pin) => {
            pipe.write_all(b"1").await?;
            pipe.write_all(pin.as_bytes()).await?;
        }
        None => pipe.write_all(b"0").await?,
    }
    pipe.write_all(b"\n").await?;
    // Wait for the helper to consume the response before disconnecting the pipe.
    let _ = pipe.read_u8().await?;
    Ok(())
}

async fn handle_requests(
    window: &WebviewWindow,
    prompts: &Prompts,
    pipe: &mut NamedPipeServer,
    lease: Uuid,
) -> io::Result<()> {
    let mut touch_hint = None;
    loop {
        pipe.connect().await?;
        if let Some(challenge) = read_challenge(pipe, lease).await {
            let kind = classify(&challenge);
            let response = if challenge.mode == "none" {
                let (hint, _) = prompt(
                    prompts,
                    window,
                    PromptView {
                        kind,
                        message: &challenge.prompt,
                        notification: true,
                        ..Default::default()
                    },
                )?;
                let _ = touch_hint.replace(hint);
                Some(Zeroizing::new(String::new()))
            } else {
                drop(touch_hint.take());
                let (_prompt, received) = prompt(
                    prompts,
                    window,
                    PromptView {
                        kind,
                        message: &challenge.prompt,
                        ..Default::default()
                    },
                )?;
                let response = tokio::select! {
                    response = received => response.ok().flatten(),
                    _ = pipe.read_u8() => None,
                };
                if kind == "pin" && response.as_ref().is_some_and(|pin| !pin.is_empty()) {
                    let (hint, _) = prompt(
                        prompts,
                        window,
                        PromptView {
                            kind: "touch",
                            message: &challenge.prompt,
                            notification: true,
                            ..Default::default()
                        },
                    )?;
                    touch_hint = Some(hint);
                }
                response.map(|pin| {
                    if kind == "pin" {
                        pin
                    } else {
                        Zeroizing::new(String::new())
                    }
                })
            };
            let _ = tokio::time::timeout(
                HANDSHAKE,
                answer(pipe, response.as_deref().map(String::as_str)),
            )
            .await;
        }
        if let Err(error) = pipe.disconnect()
            && error.raw_os_error() != Some(233)
        // ERROR_PIPE_NOT_CONNECTED
        {
            return Err(error);
        }
    }
}

pub(crate) fn bootstrap_helper() -> Option<i32> {
    if std::env::current_exe().ok()?.file_name()? != HELPER {
        return None;
    }
    Some(if askpass().is_ok() { 0 } else { 1 })
}

fn askpass() -> io::Result<()> {
    let lease = std::env::var(LEASE)
        .map_err(io::Error::other)?
        .parse()
        .map_err(io::Error::other)?;
    let mode = std::env::var("SSH_ASKPASS_PROMPT").unwrap_or_default();
    let message: Vec<_> = std::env::args_os()
        .skip(1)
        .map(|text| text.to_string_lossy().into_owned())
        .collect();
    let prompt = if message.is_empty() {
        mode.clone()
    } else {
        message.join(" ")
    };
    let start = Instant::now();
    let mut pipe = loop {
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(pipe_name(lease))
        {
            Ok(pipe) => break pipe,
            Err(error) if error.raw_os_error() == Some(231) && start.elapsed() < HANDSHAKE => {
                // ERROR_PIPE_BUSY occurs while a previous askpass process is disconnecting.
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(error) => return Err(error),
        }
    };
    serde_json::to_writer(
        &mut pipe,
        &Challenge {
            lease,
            prompt,
            mode,
        },
    )?;
    pipe.write_all(b"\n")?;
    let mut reply = Zeroizing::new(String::new());
    std::io::BufReader::new(&mut pipe)
        .take(LIMIT)
        .read_line(&mut reply)?;
    pipe.write_all(b"!")?;
    let answer = reply
        .strip_prefix('1')
        .filter(|text| text.ends_with('\n'))
        .ok_or_else(|| io::Error::other("FIDO2 prompt was cancelled"))?;
    io::stdout().lock().write_all(answer.as_bytes())
}

fn keygen_binary() -> io::Result<PathBuf> {
    if let Ok(custom) = std::env::var("NETCATTY_SSH_KEYGEN_PATH")
        && !custom.trim().is_empty()
    {
        let executable = PathBuf::from(custom.trim());
        if executable
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
        {
            return Ok(executable);
        }
        return Err(io::Error::other(
            "The OpenSSH key generator must be an executable",
        ));
    }
    std::env::var_os("PATH")
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|directory| directory.is_absolute())
        .map(|directory| directory.join("ssh-keygen.exe"))
        .find(|file| file.is_file())
        .ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "OpenSSH ssh-keygen.exe was not found",
            )
        })
}

fn put_helper(path: &Path) -> io::Result<()> {
    let executable = std::env::current_exe()?;
    if std::fs::hard_link(&executable, path).is_err() {
        std::fs::copy(executable, path)?;
    }
    Ok(())
}

fn keygen_error(message: impl AsRef<str>) -> String {
    let message = message.as_ref().trim();
    let hint = if [
        "provider",
        "fido",
        "sk_",
        "feature not supported",
        "invalid format",
        "device not found",
        "no such file",
    ]
    .iter()
    .any(|word| message.to_ascii_lowercase().contains(word))
    {
        " Ensure OpenSSH is built with libfido2 (macOS: brew install openssh libfido2) and a FIDO2 key is plugged in."
    } else {
        ""
    };
    format!("FIDO2 key generation failed: {message}.{hint}")
}

pub(super) async fn generate(
    window: &WebviewWindow,
    options: Options,
    key_type: &str,
) -> Result<(String, String), String> {
    let prompts = window.state::<Prompts>();
    let operation = Operation::start(&prompts, window);
    window.state::<AppLock>().require_unlocked()?;
    if window
        .app_handle()
        .get_webview_window(window.label())
        .is_none()
    {
        return Err(keygen_error("The originating window closed"));
    }
    let workspace = window
        .state::<TempDirs>()
        .workspace("fido-keygen")
        .map_err(|error| {
            format!("FIDO2 key generation requires TernDock temp directory: {error}")
        })?;
    let helper = workspace.path().join(HELPER);
    put_helper(&helper).map_err(|error| keygen_error(error.to_string()))?;
    let lease = operation.id;
    let mut pipe = ServerOptions::new()
        .first_pipe_instance(true)
        .reject_remote_clients(true)
        .create(pipe_name(lease))
        .map_err(|error| keygen_error(error.to_string()))?;
    let executable = keygen_binary().map_err(|error| keygen_error(error.to_string()))?;
    let helper = if executable
        .parent()
        .is_some_and(|dir| dir.join("msys-2.0.dll").is_file() || dir.join("cygwin1.dll").is_file())
    {
        helper.to_string_lossy().replace('\\', "/").into()
    } else {
        helper.into_os_string()
    };
    let key = workspace.path().join("fido_key");
    let public = key.with_extension("pub");
    let algorithm = if key_type == "ECDSA-SK" {
        "ecdsa-sk"
    } else {
        "ed25519-sk"
    };
    let mut process = tokio::process::Command::new(executable);
    process
        .args(["-t", algorithm, "-f"])
        .arg(&key)
        .args([
            "-C",
            options
                .comment
                .as_deref()
                .filter(|value| !value.is_empty())
                .unwrap_or("netcatty-fido-key"),
            "-N",
            "",
        ])
        .env("SSH_ASKPASS", helper)
        .env("SSH_ASKPASS_REQUIRE", "force")
        .env(LEASE, lease.to_string())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .creation_flags(0x08000000) // CREATE_NO_WINDOW
        .kill_on_drop(true);
    if options.resident {
        process.args(["-O", "resident"]);
    }
    if options.verify_required {
        process.args(["-O", "verify-required"]);
    }
    let mut process = process
        .spawn()
        .map_err(|error| keygen_error(error.to_string()))?;
    let diagnostics = process
        .stderr
        .take()
        .ok_or_else(|| keygen_error("Missing OpenSSH output"))?;
    let read_stderr = async {
        let mut stderr = Vec::new();
        diagnostics
            .take(1024 * 1024)
            .read_to_end(&mut stderr)
            .await?;
        Ok::<_, io::Error>(stderr)
    };
    let work = async { tokio::try_join!(process.wait(), read_stderr) };
    let (status, stderr) = tokio::select! {
        result = work => result.map_err(|error| keygen_error(error.to_string()))?,
        result = handle_requests(window, &prompts, &mut pipe, lease) => {
            return Err(keygen_error(result.err().map_or_else(|| "FIDO2 prompt stopped".into(), |error| error.to_string())));
        }
        _ = operation.cancel.cancelled() => return Err(keygen_error("The operation was cancelled")),
        _ = tokio::time::sleep(TIMEOUT) => return Err(keygen_error("OpenSSH timed out")),
    };
    if !status.success() {
        return Err(keygen_error(String::from_utf8_lossy(&stderr)));
    }
    window.state::<AppLock>().require_unlocked()?;
    let (private, public) = tokio::try_join!(
        tokio::fs::read_to_string(key),
        tokio::fs::read_to_string(public)
    )
    .map_err(|error| keygen_error(error.to_string()))?;
    Ok((private, public.trim().into()))
}
