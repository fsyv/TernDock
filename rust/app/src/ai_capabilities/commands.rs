use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex},
    time::Duration,
};

use rquickjs::{CatchResultExt, Context, Function, Object, Runtime, function::Func};
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tokio_util::sync::CancellationToken;

use super::{ChatScopes, authorize};
use crate::{
    ai_privacy::AiPrivacy,
    external_mcp::{CattyApprovals, Scope, Session, permits_ai_writes, renderer::read_terminal},
    terminal::{
        flow::{self, OutputFlow},
        interrupt_reviewed_command, local_session_pwd, write_reviewed_command,
    },
};

const MAX_COMMAND_BYTES: usize = 4096;
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;
const INITIAL_DEFAULT_MS: u64 = 60_000;

#[derive(Default)]
pub(crate) struct Commands(Mutex<Registry>);

#[derive(Default)]
struct Registry {
    active: HashMap<String, Active>,
    cancelled: HashSet<(String, String)>,
    blocklist: Option<Vec<String>>,
    inactivity_ms: Option<u64>,
}

#[derive(Clone)]
struct Active {
    owner: String,
    chat: String,
    cancel: CancellationToken,
}

struct Reservation<'a> {
    commands: &'a Commands,
    id: &'a str,
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        self.commands.0.lock().unwrap().active.remove(self.id);
    }
}

impl Commands {
    pub(super) fn chat_cancelled(&self, owner: &str, chat: &str) -> bool {
        self.0
            .lock()
            .unwrap()
            .cancelled
            .contains(&(owner.into(), chat.into()))
    }

    pub(crate) fn cancel_window(&self, owner: Option<&str>) {
        let mut registry = self.0.lock().unwrap();
        for entry in registry.active.values() {
            if owner.is_none_or(|owner| entry.owner == owner) {
                entry.cancel.cancel();
            }
        }
        registry
            .cancelled
            .retain(|(window, _)| owner.is_some_and(|owner| window != owner));
    }

    pub(crate) fn clear_chat(&self, owner: &str, chat: &str) {
        let mut registry = self.0.lock().unwrap();
        registry.cancelled.remove(&(owner.into(), chat.into()));
        for entry in registry
            .active
            .values()
            .filter(|entry| entry.owner == owner && entry.chat == chat)
        {
            entry.cancel.cancel();
        }
    }
}

#[tauri::command]
pub(crate) async fn ai_exec_terminal(
    window: WebviewWindow,
    session_id: String,
    command: String,
    chat_session_id: String,
    delegation_tag: Option<String>,
) -> Value {
    if delegation_tag.is_some() {
        return json!({"ok":false,"error":"Plugin delegated commands are unavailable"});
    }
    execute(
        &window,
        &session_id,
        &command,
        Authority::Chat(&chat_session_id),
    )
    .await
    .unwrap_or_else(|error| json!({"ok":false,"error":error}))
}

pub(crate) async fn external(
    window: &WebviewWindow,
    scope: &Scope,
    revision: u64,
    id: &str,
    command: &str,
) -> Result<Value, String> {
    execute(window, id, command, Authority::External(scope, revision)).await
}

#[tauri::command]
pub(crate) fn ai_terminal_control(window: WebviewWindow, operation: String, input: Value) -> Value {
    let result = || -> Result<(), String> {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let state = window.state::<Commands>();
        let mut registry = state.0.lock().unwrap();
        match operation.as_str() {
            "cancel" | "setCancelled" => {
                let chat = input["chatSessionId"]
                    .as_str()
                    .ok_or("A conversation ID is required")?;
                authorize(&window, chat)?;
                if input
                    .get("delegationTag")
                    .is_some_and(|value| !value.is_null())
                {
                    return Err("Plugin delegated commands are unavailable".into());
                }
                let cancelled = input["cancelled"].as_bool().unwrap_or(true);
                if operation == "setCancelled" {
                    let key = (window.label().to_owned(), chat.to_owned());
                    if cancelled {
                        if registry.cancelled.len() >= 256 && !registry.cancelled.contains(&key) {
                            return Err("Too many cancelled conversations".into());
                        }
                        registry.cancelled.insert(key);
                    } else {
                        registry.cancelled.remove(&key);
                    }
                }
                if cancelled {
                    for active in registry
                        .active
                        .values()
                        .filter(|item| item.owner == window.label() && item.chat == chat)
                    {
                        active.cancel.cancel();
                    }
                }
            }
            "blocklist" | "timeout" if matches!(window.label(), "main" | "settings") => {
                if operation == "blocklist" {
                    let patterns: Vec<String> = serde_json::from_value(input["blocklist"].clone())
                        .map_err(|_| "Invalid command blocklist")?;
                    if patterns.len() > 128 || patterns.iter().any(|pattern| pattern.len() > 1024) {
                        return Err("Command blocklist is too large".into());
                    }
                    registry.blocklist = Some(patterns);
                } else {
                    let seconds = input["timeout"]
                        .as_f64()
                        .filter(|time| time.is_finite())
                        .ok_or("Invalid command timeout")?;
                    registry.inactivity_ms = Some((seconds.clamp(1.0, 86_400.0) * 1000.0) as u64);
                }
            }
            _ => return Err("Unknown terminal command operation".into()),
        }
        Ok(())
    }();
    match result {
        Ok(()) => json!({"ok":true}),
        Err(error) => json!({"ok":false,"error":error}),
    }
}

enum Authority<'a> {
    Chat(&'a str),
    External(&'a Scope, u64),
}

impl Authority<'_> {
    fn chat_id(&self) -> &str {
        match self {
            Self::Chat(chat) => chat,
            Self::External(..) => "__external_mcp__",
        }
    }

    fn target(&self, window: &WebviewWindow, id: &str) -> Result<Session, String> {
        match self {
            Self::Chat(chat) => {
                authorize(window, chat)?;
                let selected = window
                    .state::<ChatScopes>()
                    .get(window.label(), chat)
                    .ok_or("AI terminal scope is unavailable")?;
                selected
                    .terminals
                    .iter()
                    .find(|entry| entry.id() == id)
                    .cloned()
                    .ok_or_else(|| "A connected shell terminal in this scope is required".into())
            }
            Self::External(scope, revision) => {
                scope.command_target(window.app_handle(), *revision, id)
            }
        }
    }

    async fn check_policy(&self, window: &WebviewWindow) -> Result<(), String> {
        if let Self::Chat(chat) = self {
            require_privacy(window, chat).await?;
            if !permits_ai_writes(window.app_handle()).await {
                return Err("Terminal execution is unavailable in Observer mode".into());
            }
        }
        Ok(())
    }

    async fn confirm(
        &self,
        window: &WebviewWindow,
        args: &Value,
        target: Value,
    ) -> Result<(), String> {
        let app = window.app_handle();
        match self {
            Self::Chat(_) => {
                app.state::<CattyApprovals>()
                    .confirm(app, "terminal_execute", args, target)
                    .await
            }
            Self::External(scope, _) => scope.confirm_command(app, args, target).await,
        }
    }
}

async fn execute(
    window: &WebviewWindow,
    id: &str,
    command: &str,
    authority: Authority<'_>,
) -> Result<Value, String> {
    if command.trim().is_empty()
        || command.len() > MAX_COMMAND_BYTES
        || command.chars().any(|ch| {
            matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                || ch.is_control() && !matches!(ch, '\n' | '\t')
        })
    {
        return Err("Invalid terminal command".into());
    }
    let app = window.app_handle();
    authority.check_policy(window).await?;
    let target = authority.target(window, id)?;
    if !target.supports_reviewed_command() {
        return Err("A connected shell terminal in this scope is required".into());
    }
    let flow = flow::for_session(app, window.label(), id)
        .filter(|flow| !flow.closed() && flow.destination_label() == window.label())
        .ok_or("The selected terminal is unavailable in this window")?;
    let commands = window.state::<Commands>();
    let (cancel, blocklist, idle) = {
        let mut state = commands.0.lock().unwrap();
        let key = (window.label().to_owned(), authority.chat_id().to_owned());
        if state.cancelled.contains(&key) {
            return Err("This conversation was stopped".into());
        }
        if state.active.len() >= 16 || state.active.contains_key(id) {
            return Err("The terminal already has an active command".into());
        }
        let cancel = CancellationToken::new();
        state.active.insert(
            id.into(),
            Active {
                owner: window.label().into(),
                chat: authority.chat_id().into(),
                cancel: cancel.clone(),
            },
        );
        (
            cancel,
            state.blocklist.clone(),
            Duration::from_millis(state.inactivity_ms.unwrap_or(INITIAL_DEFAULT_MS)),
        )
    };
    let _reservation = Reservation {
        commands: &commands,
        id,
    };
    let marker = format!("__NCMCP_{}__", uuid::Uuid::new_v4().simple());
    let args = json!({"range":"viewport","maxLines":32});
    let verify = || -> Result<(), String> {
        if cancel.is_cancelled()
            || !authority.target(window, id)?.same_command_target(&target)
            || !flow_matches(window, id, &flow)
        {
            return Err("The terminal or chat scope changed during command review".into());
        }
        Ok(())
    };
    let first = ready_context(window, id, &args).await?;
    let asset = app
        .asset_resolver()
        .get("rust-host/ai-pty.js".into())
        .ok_or("Original terminal command helpers are unavailable")?;
    let prepare = |context: &str, directory_state: Value, blocklist: &Option<Vec<String>>| {
        original(
            &asset.bytes,
            "prepare",
            json!({"context":context,"command":command,"marker":marker,
                "shellHint":target.shell_hint(),"directoryState":directory_state,"blocklist":blocklist}),
        )
    };
    let directory_state =
        local_session_pwd(window.clone(), id.into()).await?["directoryState"].clone();
    let prepared = prepare(&first, directory_state, &blocklist)?;
    if prepared["error"].is_string() {
        return Ok(rejected(prepared));
    }
    verify()?;
    let arguments = json!({"sessionId":id,"command":command});
    let reviewed = json!({"sessionId":id,"hostId":"","label":target.command_label(),"hostname":""});
    let revoked = async {
        loop {
            tokio::time::sleep(Duration::from_millis(150)).await;
            if verify().is_err() {
                return "The terminal or chat scope changed during command review";
            }
        }
    };
    tokio::pin!(revoked);
    tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("Terminal command was cancelled".into()),
        error = &mut revoked => return Err(error.into()),
        result = authority.confirm(window, &arguments, reviewed) => result?,
    }
    verify()?;
    authority.check_policy(window).await?;
    let revision = flow.revision();
    let current = ready_context(window, id, &args).await?;
    let current_blocklist = commands.0.lock().unwrap().blocklist.clone();
    let directory_state =
        local_session_pwd(window.clone(), id.into()).await?["directoryState"].clone();
    let checked = prepare(&current, directory_state, &current_blocklist)?;
    if checked["error"].is_string() {
        return Ok(rejected(checked));
    }
    if checked["prompt"] != prepared["prompt"] || checked["shell"] != prepared["shell"] {
        return Err("The shell changed during command review".into());
    }
    verify()?;
    let wrapped = checked["wrapped"]
        .as_str()
        .ok_or("The shell could not prepare this command")?;
    let mut output = flow.subscribe();
    flow.begin_command_display(window.label(), revision, &marker, command)?;
    let _display = ActiveDisplay {
        flow: &flow,
        marker: &marker,
    };
    let input_revision = write_reviewed_command(
        window,
        id,
        &flow,
        revision.wrapping_add(1),
        wrapped.as_bytes().to_vec(),
    )
    .await?;
    let mut parser = CommandOutput::new(&marker);
    let mut captured = String::new();
    let error = loop {
        let packet = tokio::select! {
            biased;
            _ = cancel.cancelled() => break Some("Terminal command was cancelled"),
            error = &mut revoked => break Some(error),
            result = tokio::time::timeout(idle, output.recv()) => result,
        };
        let delta = match packet {
            Ok(Ok(delta)) => delta,
            Ok(Err(_)) => break Some("Terminal output was interrupted"),
            Err(_) => break Some("Terminal command stopped producing output"),
        };
        append_output(&mut captured, &parser.push(&delta).output);
        if parser.exit_code.is_some() {
            break None;
        }
        if flow.closed() {
            break Some("The terminal closed before command completion");
        }
    };
    if error.is_some() {
        interrupt_reviewed_command(window, id, &flow, input_revision).await;
    }
    let result = original(
        &asset.bytes,
        "output",
        json!({"marker":marker,"text":captured}),
    )?;
    Ok(
        json!({"ok":error.is_none(),"stdout":result,"stderr":"","exitCode":parser.exit_code.unwrap_or(-1),"error":error}),
    )
}

fn rejected(mut value: Value) -> Value {
    value["ok"] = json!(false);
    value
}

async fn require_privacy(window: &WebviewWindow, chat: &str) -> Result<(), String> {
    let status = window
        .state::<AiPrivacy>()
        .request("checkSession".into(), json!(chat))
        .await;
    if status["ok"] == true {
        Ok(())
    } else {
        Err("AI privacy policy is unavailable for this conversation".into())
    }
}

fn flow_matches(window: &WebviewWindow, id: &str, expected: &Arc<OutputFlow>) -> bool {
    flow::for_session(window.app_handle(), window.label(), id).is_some_and(|current| {
        Arc::ptr_eq(&current, expected)
            && current.destination_label() == window.label()
            && !current.closed()
    })
}

async fn ready_context(window: &WebviewWindow, id: &str, args: &Value) -> Result<String, String> {
    let result = read_terminal(window.app_handle(), window.label(), id, args, true).await?;
    if result["ok"] != true
        || result["source"] != "live"
        || result["alternateScreen"] != false
        || result["cursorAtLineEnd"] != true
    {
        return Err("The live shell prompt is unavailable or has pending input".into());
    }
    result["readinessContext"]
        .as_str()
        .filter(|value| value.len() <= 64 * 1024)
        .map(str::to_owned)
        .ok_or_else(|| "The live shell prompt is unavailable".into())
}

fn original(script: &[u8], op: &str, input: Value) -> Result<Value, String> {
    let runtime = Runtime::new().map_err(|error| error.to_string())?;
    runtime.set_memory_limit(24 * 1024 * 1024);
    let deadline = std::time::Instant::now() + Duration::from_millis(150);
    runtime.set_interrupt_handler(Some(Box::new(move || {
        std::time::Instant::now() >= deadline
    })));
    let context = Context::full(&runtime).map_err(|error| error.to_string())?;
    let result = context.with(|ctx| {
        // The original POSIX PTY helper splits shell input by UTF-8 byte
        // length. QuickJS has no Node Buffer, including for short commands.
        let buffer = Object::new(ctx.clone()).map_err(|error| error.to_string())?;
        buffer
            .set("byteLength", Func::from(|text: String| text.len()))
            .and_then(|()| ctx.globals().set("Buffer", buffer))
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        ctx.eval::<(), _>(script)
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        let check: Function = ctx
            .globals()
            .get("NetcattyAiPty")
            .catch(&ctx)
            .map_err(|error| error.to_string())?;
        check
            .call::<_, String>((op, input.to_string()))
            .catch(&ctx)
            .map_err(|error| error.to_string())
    })?;
    serde_json::from_str(&result)
        .map_err(|_| "Invalid response from the original terminal helpers".into())
}

pub(crate) fn format_external_result(
    app: &tauri::AppHandle,
    result: Value,
) -> Result<Value, String> {
    let asset = app
        .asset_resolver()
        .get("rust-host/ai-pty.js".into())
        .ok_or("Original terminal command helpers are unavailable")?;
    original(&asset.bytes, "mcpResult", result)
}

struct ActiveDisplay<'a> {
    flow: &'a OutputFlow,
    marker: &'a str,
}

impl Drop for ActiveDisplay<'_> {
    fn drop(&mut self) {
        self.flow.end_command_display(self.marker);
    }
}

pub(crate) struct DisplayFilter(CommandOutput);

impl DisplayFilter {
    pub(crate) fn new(marker: &str) -> Self {
        Self(CommandOutput::new(marker))
    }

    pub(crate) fn marker(&self) -> &str {
        &self.0.marker
    }

    pub(crate) fn push(&mut self, data: &str) -> String {
        let mut chunk = self.0.push(data);
        chunk.output.push_str(&chunk.trailing);
        chunk.output
    }
}

struct CommandOutput {
    marker: String,
    start: String,
    end: String,
    started: bool,
    exit_code: Option<i32>,
    pending: String,
}

#[derive(Default)]
struct Chunk {
    output: String,
    trailing: String,
}

impl CommandOutput {
    fn new(marker: &str) -> Self {
        Self {
            marker: marker.into(),
            start: format!("{marker}_S"),
            end: format!("{marker}_E:"),
            started: false,
            exit_code: None,
            pending: String::new(),
        }
    }

    fn push(&mut self, data: &str) -> Chunk {
        if self.exit_code.is_some() {
            return Chunk {
                trailing: data.into(),
                ..Chunk::default()
            };
        }
        self.pending.push_str(data);
        if !self.started {
            let complete = self
                .pending
                .match_indices(&self.start)
                .find_map(|(index, marker)| {
                    let tail = &self.pending[index + marker.len()..];
                    if tail.starts_with("\r\n") {
                        Some(index + marker.len() + 2)
                    } else if tail.starts_with('\n') {
                        Some(index + marker.len() + 1)
                    } else {
                        None
                    }
                });
            let Some(complete) = complete else {
                retain_prefix_tail(&mut self.pending, &self.start, self.start.len() + 2);
                return Chunk::default();
            };
            self.pending.drain(..complete);
            self.started = true;
        }
        if let Some(index) = self.pending.find(&self.end) {
            let after = &self.pending[index + self.end.len()..];
            if let Some(line) = after.find('\n') {
                self.exit_code = after[..line].trim_end_matches('\r').parse().ok();
                if self.exit_code.is_some() {
                    let output = self.pending[..index].to_owned();
                    let trailing = after[line + 1..].to_owned();
                    self.pending.clear();
                    return Chunk { output, trailing };
                }
            }
            if after.len() <= 16 {
                let output = self.pending.drain(..index).collect();
                return Chunk {
                    output,
                    ..Chunk::default()
                };
            }
        }
        let output = retain_prefix_tail(&mut self.pending, &self.end, self.end.len());
        Chunk {
            output,
            ..Chunk::default()
        }
    }
}

fn retain_prefix_tail(pending: &mut String, marker: &str, limit: usize) -> String {
    let mut boundary = pending.len().saturating_sub(limit);
    while !pending.is_char_boundary(boundary) {
        boundary += 1;
    }
    if let Some(last) = pending[boundary..].find(&marker[..1]) {
        boundary += last;
    } else {
        boundary = pending.len();
    }
    pending.drain(..boundary).collect()
}

fn append_output(target: &mut String, text: &str) {
    target.push_str(text);
    let mut boundary = target.len().saturating_sub(MAX_OUTPUT_BYTES);
    while !target.is_char_boundary(boundary) {
        boundary += 1;
    }
    target.drain(..boundary);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pty_counts_utf8_bytes_for_posix_shell_input() {
        let helper = br#"function NetcattyAiPty(op, input) {
            return JSON.stringify(Buffer.byteLength(JSON.parse(input), 'utf8'));
        }"#;
        for text in ["", "printf 'ok'", "中'文🎧", &"字符串".repeat(120)] {
            assert_eq!(
                original(helper, "prepare", json!(text)).unwrap(),
                text.len()
            );
        }
    }

    #[test]
    fn captures_only_the_command_between_split_markers() {
        let marker = "__NCMCP_fixture__";
        let mut capture = CommandOutput::new(marker);
        let echoed = format!("PS C:\\> Write-Output '{marker}_S'; fixture\r\n{marker}_");
        assert!(capture.push(&echoed).output.is_empty());
        assert!(capture.push("S\r").output.is_empty());
        let first = capture.push("\n第一行\r\n最后一行__NCM");
        assert_eq!(first.output, "第一行\r\n最后一行");
        assert!(capture.push("CP_fixture___E:1").output.is_empty());
        let completed = capture.push("2\r\nPS C:\\> ");
        assert!(completed.output.is_empty());
        assert_eq!(capture.exit_code, Some(12));
        assert_eq!(completed.trailing, "PS C:\\> ");
    }
}
