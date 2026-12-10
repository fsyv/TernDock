mod login;
pub mod serial;
mod telnet;

use std::collections::HashMap;
use std::io;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use encoding_rs::{Decoder, Encoding, GB18030, UTF_8};
use login::{Login, Outcome};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};
use telnet::{EchoMode, Protocol, normalize_newlines};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use crate::terminal::{TerminalEvent, flow::OutputFlow, zmodem};

#[derive(Default)]
pub struct StreamSessions(Mutex<HashMap<String, Arc<Session>>>);

pub struct Session {
    owner: String,
    epoch: Option<u64>,
    kind: Kind,
    control: mpsc::Sender<Control>,
    stop: watch::Sender<bool>,
    finished: watch::Sender<bool>,
    echo: Mutex<EchoMode>,
    transfer_cancel: Mutex<Option<watch::Sender<bool>>>,
    pub(crate) output_flow: Arc<OutputFlow>,
}

enum Control {
    Input {
        bytes: Vec<u8>,
        binary: bool,
        automated: bool,
        serial_erase_char: Option<String>,
    },
    Resize(u16, u16),
    Encoding(&'static Encoding),
    UserInput,
    Transfer {
        request: serial::ymodem::Request,
        cancelled: watch::Receiver<bool>,
        reply: oneshot::Sender<Value>,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Telnet,
    Serial,
}

trait StreamIo: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> StreamIo for T {}

impl StreamSessions {
    pub fn get(&self, owner: &str, id: &str) -> Option<Arc<Session>> {
        self.0
            .lock()
            .ok()?
            .get(id)
            .filter(|session| session.output_flow.accepts(owner))
            .cloned()
    }

    pub fn close_window(&self, owner: &str) {
        if let Ok(sessions) = self.0.lock() {
            for session in sessions
                .values()
                .filter(|session| session.output_flow.owned_by(owner))
            {
                session.stop.send_replace(true);
            }
        }
    }
}

impl Session {
    pub async fn resize(&self, cols: u16, rows: u16) {
        if self.kind == Kind::Telnet {
            let _ = self.control.send(Control::Resize(cols, rows)).await;
        }
    }

    pub async fn close(&self, epoch: Option<u64>) -> Result<(), String> {
        if epoch.is_none() || epoch == self.epoch {
            let mut finished = self.finished.subscribe();
            self.stop.send_replace(true);
            timeout(Duration::from_secs(5), finished.wait_for(|done| *done))
                .await
                .map_err(|_| "Timed out waiting for the terminal connection to close")?
                .map_err(|error| error.to_string())?;
        }
        Ok(())
    }
}

struct Registration {
    window: WebviewWindow,
    id: String,
    session: Arc<Session>,
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.session.output_flow.close();
        if let Ok(mut sessions) = self.window.state::<StreamSessions>().0.lock()
            && sessions
                .get(&self.id)
                .is_some_and(|current| Arc::ptr_eq(current, &self.session))
        {
            sessions.remove(&self.id);
        }
        self.session.finished.send_replace(true);
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Options {
    session_id: String,
    hostname: String,
    port: Option<u16>,
    cols: Option<u16>,
    rows: Option<u16>,
    charset: Option<String>,
    username: Option<String>,
    password: Option<String>,
    boot_epoch: Option<u64>,
}

#[tauri::command]
pub async fn start_telnet(
    window: WebviewWindow,
    options: Options,
    output: Channel<TerminalEvent>,
) -> Result<String, String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let hostname = options.hostname.trim();
    if hostname.is_empty() || options.session_id.is_empty() {
        return Err("Telnet requires a host and session ID".into());
    }
    let size = crate::terminal::size(options.cols.unwrap_or(80), options.rows.unwrap_or(24))?;
    let port = options.port.filter(|port| *port > 0).unwrap_or(23);
    let open = async {
        timeout(
            Duration::from_secs(10),
            TcpStream::connect((hostname, port)),
        )
        .await
        .map_err(|_| format!("Connection timeout to {hostname}:{port}"))?
        .map_err(|error| format!("Failed to connect: {error}"))
        .map(|socket| {
            let _ = socket.set_nodelay(true);
            Box::new(socket) as Box<dyn StreamIo>
        })
    };
    start(
        window,
        Start {
            id: options.session_id,
            epoch: options.boot_epoch,
            charset: options.charset,
            username: options.username,
            password: options.password,
            transport: Transport::Telnet(Box::new(Protocol::new(size.cols, size.rows))),
        },
        output,
        open,
    )
    .await
}

struct Start {
    id: String,
    epoch: Option<u64>,
    charset: Option<String>,
    username: Option<String>,
    password: Option<String>,
    transport: Transport,
}

async fn start(
    window: WebviewWindow,
    options: Start,
    output: Channel<TerminalEvent>,
    open: impl Future<Output = Result<Box<dyn StreamIo>, String>>,
) -> Result<String, String> {
    let id = options.id;
    let kind = options.transport.kind();
    let (control, controls) = mpsc::channel(128);
    let (stop, mut closing) = watch::channel(false);
    let (finished, _) = watch::channel(false);
    let session = Arc::new(Session {
        owner: window.label().into(),
        epoch: options.epoch,
        kind,
        control,
        stop,
        finished,
        echo: Mutex::default(),
        transfer_cancel: Mutex::default(),
        output_flow: OutputFlow::new(
            window.label(),
            output,
            match kind {
                Kind::Telnet => "start_telnet",
                Kind::Serial => "start_serial",
            },
        ),
    });
    let previous = {
        let registry = window.state::<StreamSessions>();
        let mut sessions = registry.0.lock().map_err(|error| error.to_string())?;
        if let Some(previous) = sessions.get(&id) {
            if previous.owner != window.label()
                || !previous.output_flow.accepts(window.label())
                || previous.epoch > session.epoch
                || previous.kind != session.kind
            {
                return Err(replaced(kind).into());
            }
            previous.stop.send_replace(true);
        }
        sessions.insert(id.clone(), Arc::clone(&session))
    };
    let registration = Registration {
        window,
        id: id.clone(),
        session: Arc::clone(&session),
    };
    if let Some(previous) = previous {
        previous.close(None).await?;
    }
    let connection = tokio::select! {
        biased;
        _ = closing.wait_for(|stop| *stop) => return Err(replaced(kind).into()),
        result = open => result?,
    };
    let codec = Codec::new(encoding(options.charset.as_deref()));
    let login = Login::new(options.username, options.password);
    tauri::async_runtime::spawn(async move {
        let actor = Actor {
            transport: options.transport,
            codec,
            login,
            controls,
        };
        actor.run(connection, registration, closing).await;
    });
    Ok(id)
}

fn replaced(kind: Kind) -> &'static str {
    match kind {
        Kind::Telnet => "Telnet session start was replaced",
        Kind::Serial => "Connection superseded by a newer reconnect",
    }
}

struct Codec {
    encoding: &'static Encoding,
    decoder: Decoder,
}

impl Codec {
    fn new(encoding: &'static Encoding) -> Self {
        Self {
            encoding,
            decoder: encoding.new_decoder_without_bom_handling(),
        }
    }

    fn decode(&mut self, bytes: &[u8], eof: bool) -> String {
        let capacity = self
            .decoder
            .max_utf8_buffer_length(bytes.len())
            .unwrap_or(bytes.len() * 4 + 16);
        let mut text = String::with_capacity(capacity);
        let (result, consumed, _) = self.decoder.decode_to_string(bytes, &mut text, eof);
        debug_assert_eq!(result, encoding_rs::CoderResult::InputEmpty);
        debug_assert_eq!(consumed, bytes.len());
        text
    }

    fn encode(&self, line: &str) -> Vec<u8> {
        if self.encoding.is_ascii_compatible() {
            self.encoding.encode(line).0.into_owned()
        } else {
            line.as_bytes().to_vec()
        }
    }
}

fn encoding(label: Option<&str>) -> &'static Encoding {
    let raw = label.unwrap_or_default().trim();
    let locale = raw
        .rsplit_once('.')
        .map(|(_, suffix)| suffix.split('@').next().unwrap_or(suffix));
    for label in [Some(raw), locale].into_iter().flatten() {
        let compact: String = label
            .to_ascii_lowercase()
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        if matches!(
            compact.as_str(),
            "gb18030" | "gbk" | "gb2312" | "cp936" | "ms936"
        ) {
            return GB18030;
        }
        if let Some(encoding) = Encoding::for_label_no_replacement(label.as_bytes()) {
            return encoding;
        }
    }
    UTF_8
}

enum Transport {
    Telnet(Box<Protocol>),
    Serial,
}

impl Transport {
    fn kind(&self) -> Kind {
        match self {
            Self::Telnet(_) => Kind::Telnet,
            Self::Serial => Kind::Serial,
        }
    }

    fn wire<'a>(&'a self, connection: &'a mut dyn StreamIo) -> StreamWire<'a> {
        StreamWire {
            connection,
            telnet: match self {
                Self::Telnet(protocol) => Some(protocol),
                Self::Serial => None,
            },
        }
    }
}

struct StreamWire<'a> {
    connection: &'a mut dyn StreamIo,
    telnet: Option<&'a Protocol>,
}

impl zmodem::Wire for StreamWire<'_> {
    async fn send(&mut self, bytes: Vec<u8>) -> Result<(), String> {
        let bytes = if let Some(protocol) = self.telnet {
            protocol.input(&bytes)
        } else {
            bytes
        };
        self.connection
            .write_all(&bytes)
            .await
            .map_err(|error| error.to_string())
    }
}

struct Actor {
    transport: Transport,
    codec: Codec,
    login: Login,
    controls: mpsc::Receiver<Control>,
}

impl Actor {
    async fn run(
        mut self,
        mut connection: Box<dyn StreamIo>,
        registration: Registration,
        mut closing: watch::Receiver<bool>,
    ) {
        let result = tokio::select! {
            biased;
            _ = closing.wait_for(|stop| *stop) => Ok(()),
            result = self.stream(connection.as_mut(), &registration) => result,
        };
        drop(connection);
        registration.session.output_flow.close();
        let _ = registration.session.output_flow.event(TerminalEvent::Exit {
            session_id: registration.id.clone(),
            exit_code: Some(u32::from(result.is_err())),
            reason: if result.is_ok() { "closed" } else { "error" },
        });
    }

    async fn stream(
        &mut self,
        connection: &mut dyn StreamIo,
        registration: &Registration,
    ) -> io::Result<()> {
        let mut buffer = [0; 16 * 1024];
        let session = &registration.session;
        let mut modem = zmodem::Filter::new(
            registration.window.app_handle().clone(),
            Arc::clone(&session.output_flow),
            registration.id.clone(),
            session.kind == Kind::Telnet,
        );
        let mut pending = None;
        let mut ended = false;
        loop {
            session
                .output_flow
                .send_pending(&mut pending)
                .map_err(io::Error::other)?;
            if ended && pending.is_none() {
                break;
            }
            let can_read = pending.is_none() && session.output_flow.readable();
            let deadline = self.login.deadline();
            tokio::select! {
                command = self.controls.recv() => {
                    let Some(command) = command else { break };
                    self.control(connection, registration, command).await?;
                }
                read = connection.read(&mut buffer), if !ended && (can_read || modem.active()) => {
                    let length = read?;
                    if length == 0 {
                        let tail = self.codec.decode(&modem.finish(), true);
                        if !tail.is_empty() {
                            pending.get_or_insert_with(String::new).push_str(&tail);
                        }
                        ended = true;
                        continue;
                    }
                    let telnet_bytes;
                    let bytes = match &mut self.transport {
                        Transport::Telnet(protocol) => {
                            let received = protocol.receive(&buffer[..length]).map_err(io::Error::other)?;
                            if !received.reply.is_empty() {
                                connection.write_all(&received.reply).await?;
                            }
                            if let Some(echo) = received.echo {
                                *session.echo.lock().map_err(|error| io::Error::other(error.to_string()))? = echo;
                                self.event("echo", registration, json!(echo))?;
                            }
                            telnet_bytes = received.data;
                            &telnet_bytes
                        }
                        Transport::Serial => &buffer[..length],
                    };
                    let bytes = modem.consume(bytes, &mut self.transport.wire(connection)).await;
                    let text = self.codec.decode(&bytes, false);
                    let actions = self.login.observe(&text);
                    for line in actions.lines {
                        connection.write_all(&self.text_input(&line, None)).await?;
                    }
                    if !text.is_empty() {
                        pending.get_or_insert_with(String::new).push_str(&text);
                    }
                    session.output_flow.send_pending(&mut pending).map_err(io::Error::other)?;
                    self.login_event(registration, actions.outcome)?;
                }
                _ = modem.wake(), if can_read || modem.active() => {
                    let bytes = modem.tick(&mut self.transport.wire(connection)).await;
                    let text = self.codec.decode(&bytes, false);
                    if !text.is_empty() {
                        pending.get_or_insert_with(String::new).push_str(&text);
                    }
                }
                _ = session.output_flow.changed() => {}
                _ = async {
                    if let Some(deadline) = deadline {
                        tokio::time::sleep_until(deadline.into()).await;
                    }
                }, if deadline.is_some() => {
                    let outcome = self.login.expire();
                    self.login_event(registration, outcome)?;
                }
            }
        }
        Ok(())
    }

    async fn control(
        &mut self,
        connection: &mut dyn StreamIo,
        registration: &Registration,
        control: Control,
    ) -> io::Result<()> {
        let bytes = match control {
            Control::Resize(cols, rows) => match &mut self.transport {
                Transport::Telnet(protocol) => protocol.resize(cols, rows),
                Transport::Serial => return Ok(()),
            },
            Control::Encoding(encoding) => {
                self.codec = Codec::new(encoding);
                return Ok(());
            }
            Control::UserInput => {
                let outcome = self.login.user_input(None);
                return self.login_event(registration, outcome);
            }
            Control::Transfer {
                request,
                cancelled,
                reply,
            } => {
                let result = if registration.session.output_flow.zmodem.busy() {
                    json!({"success": false, "error": "A ZMODEM transfer is already in progress"})
                } else {
                    serial::ymodem::transfer(connection, request, cancelled).await
                };
                if let Ok(mut active) = registration.session.transfer_cancel.lock() {
                    *active = None;
                }
                let _ = reply.send(result);
                return Ok(());
            }
            Control::Input {
                bytes,
                binary,
                automated,
                serial_erase_char,
            } => {
                let text = (!binary).then(|| String::from_utf8_lossy(&bytes));
                if !automated {
                    let outcome = self.login.user_input(text.as_deref());
                    self.login_event(registration, outcome)?;
                }
                match text {
                    Some(text) => self.text_input(&text, serial_erase_char.as_deref()),
                    None => match &self.transport {
                        Transport::Telnet(protocol) => protocol.input(&bytes),
                        Transport::Serial => bytes,
                    },
                }
            }
        };
        if !bytes.is_empty() {
            connection.write_all(&bytes).await?;
        }
        Ok(())
    }

    fn text_input(&self, text: &str, serial_erase_char: Option<&str>) -> Vec<u8> {
        match &self.transport {
            Transport::Telnet(protocol) => {
                protocol.input(&self.codec.encode(&normalize_newlines(text)))
            }
            Transport::Serial => {
                if let Some(character) = serial_erase_char.filter(|character| !character.is_empty())
                    && matches!(text, "\x08" | "\x7f")
                {
                    return vec![text.as_bytes()[0]; self.codec.encode(character).len()];
                }
                self.codec.encode(text)
            }
        }
    }

    fn login_event(&self, registration: &Registration, outcome: Option<Outcome>) -> io::Result<()> {
        if let Some(outcome) = outcome {
            let name = match outcome {
                Outcome::Complete => "autoLoginComplete",
                Outcome::Cancelled => "autoLoginCancelled",
                Outcome::Incomplete if registration.session.kind == Kind::Serial => {
                    "autoLoginCancelled"
                }
                Outcome::Incomplete => return Ok(()),
            };
            self.event(
                name,
                registration,
                json!({ "bootEpoch": registration.session.epoch }),
            )?;
        }
        Ok(())
    }

    fn event(
        &self,
        name: &'static str,
        registration: &Registration,
        mut payload: Value,
    ) -> io::Result<()> {
        payload["sessionId"] = json!(registration.id);
        registration
            .session
            .output_flow
            .event(TerminalEvent::Telnet { name, payload })
            .map_err(io::Error::other)
    }
}

#[tauri::command]
pub async fn write_stream(
    window: WebviewWindow,
    session_id: String,
    bytes: Vec<u8>,
    binary: bool,
    automated: bool,
    serial_erase_char: Option<String>,
) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if let Some(session) = window
        .state::<StreamSessions>()
        .get(window.label(), &session_id)
    {
        if session.output_flow.zmodem.blocks(&bytes) {
            return Ok(());
        }
        {
            let active = session
                .transfer_cancel
                .lock()
                .map_err(|error| error.to_string())?;
            if let Some(cancel) = &*active {
                if !automated && !binary && bytes == [3] {
                    cancel.send_replace(true);
                }
                return Ok(());
            }
        }
        session
            .control
            .send(Control::Input {
                bytes,
                binary,
                automated,
                serial_erase_char,
            })
            .await
            .map_err(|error| error.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn telnet_echo(window: WebviewWindow, session_id: &str) -> Option<Value> {
    let session = window
        .state::<StreamSessions>()
        .get(window.label(), session_id)?;
    let mut mode = json!(*session.echo.lock().ok()?);
    mode["sessionId"] = json!(session_id);
    mode["success"] = json!(true);
    Some(mode)
}

#[tauri::command]
pub async fn stream_input(window: WebviewWindow, session_id: String) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    if let Some(session) = window
        .state::<StreamSessions>()
        .get(window.label(), &session_id)
    {
        let _ = session.control.send(Control::UserInput).await;
    }
    Ok(())
}

#[tauri::command]
pub async fn stream_encoding(window: WebviewWindow, session_id: String, charset: String) -> Value {
    if let Some(session) = window
        .state::<StreamSessions>()
        .get(window.label(), &session_id)
    {
        let selected = encoding(Some(&charset));
        if session
            .control
            .send(Control::Encoding(selected))
            .await
            .is_ok()
        {
            return json!({ "success": true, "encoding": selected.name().to_ascii_lowercase() });
        }
    }
    json!({ "success": false, "error": "Session not found" })
}
