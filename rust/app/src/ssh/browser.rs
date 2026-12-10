use std::net::Ipv4Addr;
use std::sync::Arc;

use serde_json::Value;
use tauri::{Manager, WebviewWindow, ipc::Channel};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use super::{SshOptions, SshSessions, TerminalEvent, Transport, message, port_forward, route};

const MAX_PAGE_CONNECTIONS: usize = 256;

#[derive(Clone)]
pub(crate) enum State {
    Connecting,
    Connected,
    Disconnected(String),
}

impl State {
    pub(crate) fn is_connected(&self) -> bool {
        matches!(self, Self::Connected)
    }

    pub(crate) fn phase(&self) -> &'static str {
        match self {
            Self::Connecting => "connecting",
            Self::Connected => "connected",
            Self::Disconnected(_) => "disconnected",
        }
    }

    pub(crate) fn error(&self) -> Option<&str> {
        match self {
            Self::Disconnected(error) => Some(error),
            _ => None,
        }
    }
}

pub(crate) struct BrowserTunnel {
    port: u16,
    stop: CancellationToken,
    state: watch::Sender<State>,
    retry: mpsc::Sender<()>,
}

impl BrowserTunnel {
    pub(crate) async fn start(
        window: WebviewWindow,
        host_id: &str,
        options: Value,
        output: Channel<TerminalEvent>,
    ) -> Result<Self, String> {
        if options.get("hostId").and_then(Value::as_str) != Some(host_id)
            || options.get("type").and_then(Value::as_str) != Some("dynamic")
        {
            return Err("Invalid host browser request".into());
        }
        let attempt_id = format!("host-browser-{}", Uuid::new_v4());
        connection_options(&options, &attempt_id)?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .map_err(message)?;
        let port = listener.local_addr().map_err(message)?.port();
        let (state, _) = watch::channel(State::Connecting);
        let (link, current) = watch::channel(None);
        let (retry, requests) = mpsc::channel(1);
        let stop = CancellationToken::new();
        let control = crate::loopback_control::register(port);
        let browser_stop = stop.clone();
        tauri::async_runtime::spawn(async move {
            let _control = control;
            serve(listener, current, browser_stop).await;
        });
        tauri::async_runtime::spawn(
            ConnectionTask {
                window,
                attempt_id,
                options,
                output,
                state: state.clone(),
                link,
                stop: stop.clone(),
            }
            .run(requests),
        );
        Ok(Self {
            port,
            stop,
            state,
            retry,
        })
    }

    pub(crate) fn port(&self) -> u16 {
        self.port
    }

    pub(crate) fn state(&self) -> State {
        self.state.borrow().clone()
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<State> {
        self.state.subscribe()
    }

    pub(crate) fn retry(&self) {
        let requested = self.state.send_if_modified(|state| {
            if !matches!(state, State::Disconnected(_)) {
                return false;
            }
            *state = State::Connecting;
            true
        });
        if requested && self.retry.try_send(()).is_err() {
            self.state
                .send_replace(State::Disconnected("The browser connection closed".into()));
        }
    }
}

impl Drop for BrowserTunnel {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

fn connection_options(options: &Value, session_id: &str) -> Result<SshOptions, String> {
    let mut options: SshOptions = serde_json::from_value(options.clone()).map_err(message)?;
    options.session_id = session_id.into();
    if options.username.trim().is_empty() {
        options.username = "root".into();
    }
    options.validate()?;
    Ok(options)
}

struct Link {
    transport: Arc<Transport>,
    stop: CancellationToken,
}

struct ConnectionTask {
    window: WebviewWindow,
    attempt_id: String,
    options: Value,
    output: Channel<TerminalEvent>,
    state: watch::Sender<State>,
    link: watch::Sender<Option<Link>>,
    stop: CancellationToken,
}

impl ConnectionTask {
    async fn attempt(&self) -> String {
        let options = match connection_options(&self.options, &self.attempt_id) {
            Ok(options) => options,
            Err(error) => return error,
        };
        let result = tokio::select! {
            biased;
            _ = self.stop.cancelled() => {
                self.window.state::<SshSessions>().cancel_host_keys(self.window.label(), &self.attempt_id);
                return "The browser connection closed".into();
            }
            result = route::authenticate(self.window.clone(), options, self.output.clone(), "external") => result,
        };
        let transport = match result {
            Ok(transport) => transport,
            Err(error) => return error,
        };
        let stop = self.stop.child_token();
        self.link.send_replace(Some(Link {
            transport: Arc::clone(&transport),
            stop: stop.clone(),
        }));
        self.state.send_replace(State::Connected);
        let mut disconnected = transport.disconnected.clone();
        tokio::select! {
            biased;
            _ = self.stop.cancelled() => {},
            _ = disconnected.changed() => {},
        }
        stop.cancel();
        self.link.send_replace(None);
        transport.abort.cancel();
        "SSH connection closed".into()
    }

    async fn run(self, mut requests: mpsc::Receiver<()>) {
        loop {
            let error = self.attempt().await;
            self.state.send_replace(State::Disconnected(error));
            tokio::select! {
                biased;
                _ = self.stop.cancelled() => return,
                request = requests.recv() => {
                    if request.is_none() {
                        return;
                    }
                },
            }
        }
    }
}

async fn serve(
    listener: TcpListener,
    current: watch::Receiver<Option<Link>>,
    stop: CancellationToken,
) {
    let mut sockets = JoinSet::new();
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            _ = sockets.join_next(), if !sockets.is_empty() => {},
            accepted = listener.accept(), if sockets.len() < MAX_PAGE_CONNECTIONS => {
                let Ok((socket, peer)) = accepted else {
                    stop.cancel();
                    break;
                };
                if let Some(link) = current.borrow().as_ref().filter(|link| !link.stop.is_cancelled()) {
                    sockets.spawn(port_forward::outgoing(
                        socket, peer, Arc::clone(&link.transport), None, link.stop.clone(),
                    ));
                }
            }
        }
    }
}
