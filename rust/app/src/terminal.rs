#[cfg(windows)]
mod directory;
pub(crate) mod flow;
#[cfg(unix)]
mod posix_output;
pub(crate) mod zmodem;

use std::collections::HashMap;
use std::io::{Read, Write};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use portable_pty::{Child, ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use uuid::Uuid;

use crate::shell;
use crate::ssh::system::tmux::TmuxCache;

#[derive(Default)]
pub struct Terminals(Mutex<HashMap<String, Arc<Session>>>);

impl Terminals {
    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn contains(&self, owner: &str, id: &str) -> bool {
        self.session(owner, id).is_some()
    }

    pub(crate) fn tmux_cache(&self, owner: &str, id: &str) -> Option<Arc<TmuxCache>> {
        self.session(owner, id)
            .map(|session| Arc::clone(&session.tmux))
    }

    fn session(&self, owner: &str, id: &str) -> Option<Arc<Session>> {
        self.0
            .lock()
            .ok()?
            .get(id)
            .filter(|session| session.output.accepts(owner))
            .cloned()
    }

    pub fn close_window(&self, owner: &str) {
        let sessions = self
            .0
            .lock()
            .map(|map| {
                map.values()
                    .filter(|session| session.output.owned_by(owner))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for session in sessions {
            session.request_close();
        }
    }
}

pub(crate) struct Session {
    owner: String,
    epoch: Option<u64>,
    master: Mutex<Option<Box<dyn MasterPty + Send>>>,
    writer: Mutex<Option<Box<dyn Write + Send>>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    lifecycle: Mutex<Lifecycle>,
    changed: Condvar,
    output: Arc<flow::OutputFlow>,
    tmux: Arc<TmuxCache>,
    #[cfg(windows)]
    process: Option<netcatty_windows_webview::processes::Process>,
    #[cfg(target_os = "macos")]
    process: Option<u32>,
    #[cfg(windows)]
    directory: Mutex<Option<Arc<directory::Directory>>>,
}

#[derive(Default)]
struct Lifecycle {
    closing: bool,
    draining: bool,
    done: bool,
}

impl Session {
    pub(crate) fn request_close(&self) {
        if let Ok(mut lifecycle) = self.lifecycle.lock() {
            if lifecycle.closing || lifecycle.draining {
                return;
            }
            lifecycle.closing = true;
            self.output.close();
        }
        #[cfg(windows)]
        if let Some(directory) = self.directory() {
            directory.invalidate();
        }
        if let Ok(mut killer) = self.killer.lock() {
            // A successful ConPTY TerminateProcess can return an error from portable-pty.
            // The waiter determines when the process actually exits.
            let _ = killer.kill();
        }
    }

    fn send_output(&self, text: String) {
        if self.output.send_blocking(text).is_err() {
            self.request_close();
        }
    }

    pub(crate) async fn write(self: &Arc<Self>, bytes: Vec<u8>) -> Result<(), String> {
        let session = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            let mut writer = session.writer.lock().map_err(|error| error.to_string())?;
            let writer = writer.as_mut().ok_or("Local terminal is closed")?;
            #[cfg(windows)]
            if let Some(directory) = session.directory() {
                directory.observe_input(&bytes);
            }
            writer.write_all(&bytes).map_err(|error| error.to_string())
        })
        .await
        .map_err(|error| error.to_string())?
    }

    #[cfg(windows)]
    fn directory(&self) -> Option<Arc<directory::Directory>> {
        self.directory.lock().ok()?.clone()
    }

    #[cfg(any(windows, target_os = "macos"))]
    fn can_read_directory(&self, owner: &str) -> bool {
        self.output.owned_by(owner)
            && self
                .lifecycle
                .lock()
                .is_ok_and(|lifecycle| !lifecycle.closing && !lifecycle.draining)
    }

    pub(crate) async fn resize(self: &Arc<Self>, dimensions: PtySize) -> Result<(), String> {
        let session = Arc::clone(self);
        tauri::async_runtime::spawn_blocking(move || {
            if let Some(master) = session
                .master
                .lock()
                .map_err(|error| error.to_string())?
                .as_ref()
            {
                master
                    .resize(dimensions)
                    .map_err(|error| error.to_string())?;
            }
            Ok(())
        })
        .await
        .map_err(|error| error.to_string())?
    }
}

#[derive(Deserialize, Default)]
#[serde(default, rename_all = "camelCase")]
pub struct StartOptions {
    session_id: Option<String>,
    boot_epoch: Option<u64>,
    shell: Option<String>,
    shell_args: Option<Vec<String>>,
    cwd: Option<String>,
    cols: Option<u16>,
    rows: Option<u16>,
    env: HashMap<String, String>,
}

#[derive(Clone, Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum TerminalEvent {
    Output {
        data: String,
    },
    LogOutput {
        data: String,
    },
    Replay {
        data: String,
    },
    OutputDrain {
        session_id: String,
        request_id: String,
    },
    MoshReady {
        session_id: String,
        boot_epoch: Option<u64>,
    },
    Zmodem {
        payload: serde_json::Value,
    },
    ZmodemOverwrite {
        session_id: String,
        request_id: Uuid,
        filename: String,
    },
    Exit {
        session_id: String,
        exit_code: Option<u32>,
        reason: &'static str,
    },
    HostKey {
        request: serde_json::Value,
    },
    HostKeyCancelled {
        request: serde_json::Value,
    },
    ChainProgress {
        request: serde_json::Value,
    },
    SftpProgress {
        request: serde_json::Value,
    },
    ConnectionReuseFallback {
        session_id: String,
        source_session_id: String,
    },
    KeyboardInteractive {
        request: serde_json::Value,
    },
    KeyboardInteractiveCancelled {
        request: serde_json::Value,
    },
    Passphrase {
        request: serde_json::Value,
    },
    PassphraseTimeout {
        request: serde_json::Value,
    },
    PassphraseCancelled {
        request: serde_json::Value,
    },
    PassphraseAuthFailed {
        request: serde_json::Value,
    },
    AuthFailed {
        request: serde_json::Value,
    },
    Telnet {
        name: &'static str,
        payload: serde_json::Value,
    },
}

pub fn size(cols: u16, rows: u16) -> Result<PtySize, String> {
    if !(1..=32767).contains(&cols) || !(1..=32767).contains(&rows) {
        return Err("Terminal dimensions must be between 1 and 32767".into());
    }
    Ok(PtySize {
        cols,
        rows,
        pixel_width: 0,
        pixel_height: 0,
    })
}

// Keep an incomplete UTF-8 code point for the next read. Invalid bytes in a
// complete sequence use the same replacement character as Node's decoder.
pub fn decode(buffer: &mut Vec<u8>, eof: bool) -> String {
    let mut complete = 0;
    while complete < buffer.len() {
        match std::str::from_utf8(&buffer[complete..]) {
            Ok(_) => {
                complete = buffer.len();
            }
            Err(error) => {
                complete += error.valid_up_to();
                let Some(length) = error.error_len() else {
                    break;
                };
                complete += length;
            }
        }
    }
    if eof {
        complete = buffer.len();
    }
    let text = String::from_utf8_lossy(&buffer[..complete]).into_owned();
    buffer.drain(..complete);
    text
}

pub(crate) struct StartedPty {
    pub(crate) session: Arc<Session>,
    reader: Box<dyn Read + Send>,
    child: Box<dyn Child + Send + Sync>,
}

impl StartedPty {
    pub(crate) fn spawn(
        command: CommandBuilder,
        dimensions: PtySize,
        owner: &str,
        epoch: Option<u64>,
        output: Arc<flow::OutputFlow>,
    ) -> Result<Self, String> {
        let pair = native_pty_system()
            .openpty(dimensions)
            .map_err(|error| error.to_string())?;
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|error| error.to_string())?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|error| error.to_string())?;
        let child = pair
            .slave
            .spawn_command(command)
            .map_err(|error| error.to_string())?;
        drop(pair.slave);

        let session = Arc::new(Session {
            owner: owner.into(),
            epoch,
            master: Mutex::new(Some(pair.master)),
            writer: Mutex::new(Some(writer)),
            killer: Mutex::new(child.clone_killer()),
            lifecycle: Mutex::default(),
            changed: Condvar::new(),
            output,
            tmux: Arc::new(TmuxCache::default()),
            #[cfg(windows)]
            process: child.process_id().and_then(netcatty_windows_webview::processes::Process::open),
            #[cfg(target_os = "macos")]
            process: child.process_id().filter(|pid| *pid != 0),
            #[cfg(windows)]
            directory: Mutex::default(),
        });
        Ok(Self {
            session,
            reader,
            child,
        })
    }

    pub(crate) fn run(
        self,
        app: &tauri::AppHandle,
        session_id: String,
        start_sequence: Option<&'static str>,
        exit_sequence: Option<&'static str>,
        cleanup: impl FnOnce() + Send + 'static,
    ) {
        let Self {
            session,
            reader,
            mut child,
        } = self;
        #[cfg(not(unix))]
        let _ = app;
        #[cfg(unix)]
        let reader = posix_output::Reader::start(
            app.clone(),
            Arc::clone(&session),
            session_id.clone(),
            reader,
            start_sequence,
        );
        #[cfg(not(unix))]
        let consumer = Arc::clone(&session);
        #[cfg(not(unix))]
        let reader = thread::spawn(move || {
            let mut reader = reader;
            #[cfg(windows)]
            let directory = consumer.directory();
            let send = |text: String| {
                #[cfg(windows)]
                let text = if let Some(directory) = &directory {
                    directory.consume(&text)
                } else {
                    text
                };
                if !text.is_empty() {
                    consumer.send_output(text);
                }
            };
            if let Some(sequence) = start_sequence {
                consumer.send_output(sequence.into());
            }
            let mut pending = Vec::new();
            let mut chunk = [0; 8192];
            loop {
                match reader.read(&mut chunk) {
                    Ok(0) => break,
                    Ok(length) => pending.extend_from_slice(&chunk[..length]),
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
                send(decode(&mut pending, false));
            }
            if !pending.is_empty() {
                send(decode(&mut pending, true));
            }
        });
        thread::spawn(move || {
            let status = child.wait().ok();
            let closing = session.lifecycle.lock().is_ok_and(|mut lifecycle| {
                lifecycle.draining = true;
                session.output.finish_local_output();
                lifecycle.closing
            });
            // Drain the reader while ConPTY writes its last frame and finishes terminal queries.
            if let Ok(mut master) = session.master.lock() {
                drop(master.take());
            }
            if let Ok(mut writer) = session.writer.lock() {
                drop(writer.take());
            }
            #[cfg(unix)]
            reader.join();
            #[cfg(not(unix))]
            let _ = reader.join();
            #[cfg(windows)]
            if let Ok(mut directory) = session.directory.lock() {
                directory.take();
            }
            if let Some(sequence) = exit_sequence.filter(|_| !closing) {
                session.send_output(sequence.into());
            }
            session.output.close();
            let _ = session.output.event(TerminalEvent::Exit {
                session_id,
                exit_code: status.map(|status| status.exit_code()),
                reason: if closing { "closed" } else { "exited" },
            });
            if let Ok(mut lifecycle) = session.lifecycle.lock() {
                lifecycle.done = true;
                session.changed.notify_all();
            }
            cleanup();
        });
    }
}

#[tauri::command]
pub async fn start_local(
    window: WebviewWindow,
    options: StartOptions,
    output: Channel<TerminalEvent>,
) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        window
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        let (shell, args) = shell::resolve(options.shell, options.shell_args);
        #[cfg(windows)]
        let args = shell::windows::launch_args(
            &shell,
            args,
            options
                .cwd
                .as_ref()
                .is_some_and(|path| !path.trim().is_empty()),
        );
        #[cfg(windows)]
        let integration = directory::prepare(
            &shell,
            &args,
            &options.env,
            &window.state::<crate::temp_dirs::TempDirs>(),
        );
        let mut command = CommandBuilder::new(shell);
        #[cfg(windows)]
        let args = integration
            .as_ref()
            .map_or(args.as_slice(), |integration| integration.args.as_slice());
        command.args(args);
        let cwd = options
            .cwd
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .map(shell::expand_home)
            .filter(|path| path.is_dir())
            .or_else(dirs::home_dir);
        if let Some(cwd) = cwd {
            command.cwd(cwd);
        }
        #[cfg(target_os = "macos")]
        crate::macos::local_shell_defaults(&mut command);
        for (name, value) in options.env {
            command.env(name, value);
        }
        #[cfg(windows)]
        if let Some(integration) = &integration {
            for (name, value) in &integration.env {
                command.env(name, value);
            }
        }
        command.env("TERM", "xterm-256color");
        command.env("COLORTERM", "truecolor");
        let dimensions = size(options.cols.unwrap_or(80), options.rows.unwrap_or(24))?;
        let id = options
            .session_id
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| Uuid::new_v4().to_string());

        let terminals = window.state::<Terminals>();
        let mut sessions = terminals.0.lock().map_err(|error| error.to_string())?;
        if sessions.get(&id).is_some_and(|current| {
            current.owner != window.label()
                || !current.output.accepts(window.label())
                || current.epoch >= options.boot_epoch
        }) {
            return Err("Local session superseded by an existing session".into());
        }
        let pty = StartedPty::spawn(
            command,
            dimensions,
            window.label(),
            options.boot_epoch,
            flow::OutputFlow::new(window.label(), output, "start_local"),
        )?;
        #[cfg(windows)]
        if let Some(directory) =
            integration.and_then(|integration| integration.bind(pty.child.process_id()))
        {
            *pty.session.directory.lock().unwrap() = Some(Arc::new(directory));
        }
        let session = Arc::clone(&pty.session);
        let replaced = sessions.insert(id.clone(), Arc::clone(&session));
        drop(sessions);
        if let Some(replaced) = replaced {
            replaced.request_close();
        }

        let session_id = id.clone();
        let app = window.app_handle().clone();
        pty.run(&app, id.clone(), None, None, move || {
            if let Ok(mut sessions) = window.state::<Terminals>().0.lock()
                && sessions
                    .get(&session_id)
                    .is_some_and(|current| Arc::ptr_eq(current, &session))
            {
                sessions.remove(&session_id);
            }
        });
        Ok(id)
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(any(windows, target_os = "macos"))]
fn session_directory_reply_valid(
    window: &WebviewWindow,
    session_id: &str,
    session: &Arc<Session>,
) -> bool {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()
        .is_ok()
        && session.can_read_directory(window.label())
        && window
            .state::<Terminals>()
            .session(window.label(), session_id)
            .is_some_and(|current| Arc::ptr_eq(&current, session))
}

#[cfg(any(windows, target_os = "macos"))]
#[tauri::command]
pub async fn pty_get_child_processes(window: WebviewWindow, session_id: String) -> Result<Vec<serde_json::Value>, String> {
    window.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let session = window.state::<Terminals>().session(window.label(), &session_id);
    let Some(process) = session.as_ref().and_then(|session| session.process) else {
        return Ok(Vec::new());
    };
    #[cfg(target_os = "macos")]
    let entries = crate::macos::children(process).await;
    #[cfg(windows)]
    let entries = tauri::async_runtime::spawn_blocking(move || process.children())
        .await.map_err(|error| error.to_string())?;
    if window.state::<crate::app_lock::AppLock>().require_unlocked().is_err()
        || !window.state::<Terminals>().session(window.label(), &session_id)
            .zip(session).is_some_and(|(current, original)| Arc::ptr_eq(&current, &original)) {
        return Ok(Vec::new());
    }
    Ok(entries.into_iter().map(|(pid, command)| serde_json::json!({"pid": pid, "command": command})).collect())
}

#[cfg(target_os = "macos")]
pub async fn local_session_pwd(
    window: WebviewWindow,
    session_id: String,
) -> Result<serde_json::Value, String> {
    window.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let missing = || serde_json::json!({"success": false, "error": "Could not determine cwd"});
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), &session_id)
        .filter(|session| session.can_read_directory(window.label()))
    else {
        return Ok(missing());
    };
    if let Some(pid) = session.process
        && let Some(cwd) = crate::macos::cwd(pid).await
        && session_directory_reply_valid(&window, &session_id, &session)
    {
        return Ok(serde_json::json!({"success": true, "cwd": cwd}));
    }
    Ok(missing())
}

#[cfg(windows)]
#[tauri::command]
pub async fn local_session_pwd(
    window: WebviewWindow,
    session_id: String,
) -> Result<serde_json::Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let missing = || directory::unavailable("Could not determine cwd");
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), &session_id)
    else {
        return Ok(missing());
    };
    if !session.can_read_directory(window.label()) {
        return Ok(missing());
    }
    let Some(directory) = session.directory() else {
        return Ok(missing());
    };
    let result = directory.read().await;
    Ok(
        if session_directory_reply_valid(&window, &session_id, &session) {
            result
        } else {
            missing()
        },
    )
}

#[cfg(windows)]
#[tauri::command]
pub async fn read_local_session_directory(
    window: WebviewWindow,
    session_id: String,
    operation: String,
    path: String,
) -> Result<serde_json::Value, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), &session_id)
    else {
        return Ok(directory::path_unavailable());
    };
    if !session.can_read_directory(window.label()) {
        return Ok(directory::path_unavailable());
    }
    let Some(directory) = session.directory() else {
        return Ok(directory::path_unavailable());
    };
    let result = directory.read_path(&operation, &path).await;
    Ok(
        if session_directory_reply_valid(&window, &session_id, &session) {
            result
        } else {
            directory::path_unavailable()
        },
    )
}

#[tauri::command]
pub async fn write_local(
    window: WebviewWindow,
    session_id: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    #[cfg(any(windows, target_os = "macos"))]
    if let Some(flow) = flow::for_session(window.app_handle(), window.label(), &session_id) {
        flow.update_input();
    }
    write_terminal(&window, &session_id, bytes).await
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn write_reviewed_command(
    window: &WebviewWindow, id: &str, expected_flow: &Arc<flow::OutputFlow>, revision: u64, bytes: Vec<u8>,
) -> Result<u64, String> {
    window.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let flow = flow::for_session(window.app_handle(), window.label(), id)
        .filter(|flow| Arc::ptr_eq(flow, expected_flow) && flow.destination_label() == window.label())
        .ok_or("The terminal changed during command review")?;
    let input = flow.claim_command_input(revision).ok_or("The terminal changed before the approved command was sent")?;
    write_terminal(window, id, bytes).await?;
    Ok(input)
}

#[cfg(any(windows, target_os = "macos"))]
pub(crate) async fn interrupt_reviewed_command(
    window: &WebviewWindow, id: &str, expected_flow: &Arc<flow::OutputFlow>, input_revision: u64,
) {
    if flow::for_session(window.app_handle(), window.label(), id).is_some_and(|flow| {
            Arc::ptr_eq(&flow, expected_flow) && flow.destination_label() == window.label()
                && !flow.closed() && flow.claim_command_interrupt(input_revision)
        }) {
        let _ = write_terminal(window, id, vec![3]).await;
    }
}

async fn write_terminal(window: &WebviewWindow, session_id: &str, bytes: Vec<u8>) -> Result<(), String> {
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), session_id)
    else {
        return window
            .state::<crate::ssh::SshSessions>()
            .write(window.label(), session_id, bytes)
            .await;
    };
    if session.output.zmodem.blocks(&bytes) {
        return Ok(());
    }
    session.write(bytes).await
}

#[tauri::command]
#[cfg(windows)]
pub async fn clear_pty_screen(window: WebviewWindow, session_id: String) -> Result<(), String> {
    window.state::<crate::app_lock::AppLock>().require_unlocked()?;
    let Some(session) = window.state::<Terminals>().session(window.label(), &session_id) else {
        return Ok(());
    };
    tauri::async_runtime::spawn_blocking(move || {
        let master = session.master.lock().map_err(|error| error.to_string())?;
        if let Some(master) = master.as_ref() {
            master.clear_screen().map_err(|error| error.to_string())?;
        }
        Ok(())
    }).await.map_err(|error| error.to_string())?
}

#[tauri::command]
pub async fn resize_local(
    window: WebviewWindow,
    session_id: String,
    cols: u16,
    rows: u16,
) -> Result<(), String> {
    if let Some(session) = window
        .state::<crate::stream_terminal::StreamSessions>()
        .get(window.label(), &session_id)
    {
        size(cols, rows)?;
        session.resize(cols, rows).await;
        return Ok(());
    }
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), &session_id)
    else {
        return window
            .state::<crate::ssh::SshSessions>()
            .resize(window.label(), &session_id, cols, rows)
            .await;
    };
    session.resize(size(cols, rows)?).await
}

#[tauri::command]
pub async fn close_local(
    window: WebviewWindow,
    session_id: String,
    boot_epoch: Option<u64>,
) -> Result<(), String> {
    if let Some(session) = window
        .state::<crate::stream_terminal::StreamSessions>()
        .get(window.label(), &session_id)
    {
        return session.close(boot_epoch).await;
    }
    let Some(session) = window
        .state::<Terminals>()
        .session(window.label(), &session_id)
    else {
        return window
            .state::<crate::ssh::SshSessions>()
            .close(window.label(), &session_id, boot_epoch)
            .await;
    };
    if boot_epoch.is_some() && boot_epoch != session.epoch {
        return Ok(());
    }
    tauri::async_runtime::spawn_blocking(move || {
        session.request_close();
        let lifecycle = session
            .lifecycle
            .lock()
            .map_err(|error| error.to_string())?;
        let (lifecycle, _) = session
            .changed
            .wait_timeout_while(lifecycle, Duration::from_secs(5), |lifecycle| {
                !lifecycle.done
            })
            .map_err(|error| error.to_string())?;
        if lifecycle.done {
            Ok(())
        } else {
            Err("Timed out waiting for local terminal to close".into())
        }
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf8_decoder_preserves_chars_split_across_reads() {
        let bytes = "a你好".as_bytes();
        let mut buffer = bytes[..3].to_vec();
        assert_eq!(decode(&mut buffer, false), "a");
        buffer.extend_from_slice(&bytes[3..]);
        assert_eq!(decode(&mut buffer, false), "你好");
        assert!(buffer.is_empty());
    }

    #[test]
    fn utf8_decoder_flushes_incomplete_final_character() {
        let mut buffer = vec![b'a', 0xe5, 0x80];
        assert_eq!(decode(&mut buffer, true), "a\u{fffd}");
        assert!(buffer.is_empty());
    }
}
