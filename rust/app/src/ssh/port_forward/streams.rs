use std::collections::HashMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::{Channel, client};
use tokio::io::{AsyncReadExt, AsyncWriteExt, copy_bidirectional};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{ForwardType, ListenerOptions};
use crate::ssh::{Transport, message, proxy};

const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const CONNECTION_LIMIT: usize = 256;

#[derive(Default)]
pub(in crate::ssh) struct RemoteRoutes(Mutex<HashMap<(String, u16), mpsc::Sender<Incoming>>>);

struct Incoming {
    channel: Channel<client::Msg>,
    reply: client::ChannelOpenHandle,
    #[cfg(windows)]
    origin: (String, u32),
}

fn normalized(address: &str) -> String {
    let address = proxy::unbracket(address.trim());
    address.parse::<IpAddr>().map_or_else(
        |_| address.to_ascii_lowercase(),
        |ip| ip.to_canonical().to_string(),
    )
}

fn matches_bind(bind: &str, address: &str) -> bool {
    let ip = address.parse::<IpAddr>().ok();
    match bind {
        "" | "*" => true,
        "0.0.0.0" => ip.is_some_and(|ip| ip.is_ipv4()),
        "::" => ip.is_some(),
        "localhost" | "127.0.0.1" | "::1" => matches!(address, "localhost" | "127.0.0.1" | "::1"),
        _ => false,
    }
}

impl RemoteRoutes {
    pub(in crate::ssh) fn incoming(
        &self,
        destination: (&str, u32),
        #[cfg_attr(not(windows), allow(unused_variables))] origin: (&str, u32),
        channel: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
    ) {
        let Ok(port) = u16::try_from(destination.1) else {
            return;
        };
        let routes = self.0.lock().unwrap();
        let address = normalized(destination.0);
        let recipient = routes.get(&(address.clone(), port)).or_else(|| {
            let mut matches = routes.iter().filter_map(|((bind, bound_port), listener)| {
                (*bound_port == port && matches_bind(bind, &address)).then_some(listener)
            });
            let recipient = matches.next()?;
            matches.next().is_none().then_some(recipient)
        });
        if let Some(recipient) = recipient {
            // A dropped reply rejects unsolicited, stopped, or saturated routes.
            let _ = recipient.try_send(Incoming {
                channel,
                reply,
                #[cfg(windows)]
                origin: (origin.0.to_owned(), origin.1),
            });
        }
    }
}

struct Registration {
    routes: Arc<RemoteRoutes>,
    key: (String, u16),
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.routes.0.lock().unwrap().remove(&self.key);
    }
}

enum Source {
    Listener(TcpListener, crate::loopback_control::Registration),
    Remote(Registration, mpsc::Receiver<Incoming>),
}

pub(super) struct Bound {
    source: Source,
    pub(super) port: u16,
}

pub(super) async fn bind(
    transport: &Arc<Transport>,
    rule: &ListenerOptions,
    stop: &CancellationToken,
) -> Result<Option<Bound>, String> {
    if rule.kind != ForwardType::Remote {
        return tokio::select! {
            biased;
            _ = stop.cancelled() => Ok(None),
            socket = TcpListener::bind((proxy::unbracket(&rule.bind_address), rule.local_port)) => {
                let socket = socket.map_err(message)?;
                let port = socket.local_addr().map_err(message)?.port();
                let control = crate::loopback_control::register(port);
                Ok(Some(Bound { source: Source::Listener(socket, control), port }))
            }
        };
    }

    let request = transport
        .connection
        .tcpip_forward(&rule.bind_address, u32::from(rule.local_port));
    tokio::pin!(request);
    let result = tokio::select! {
        biased;
        result = timeout(OPEN_TIMEOUT, &mut request) => result,
        _ = stop.cancelled() => timeout(CLOSE_TIMEOUT, &mut request).await,
    };
    let allocation = match result {
        Ok(Ok(port)) => {
            if rule.local_port == 0 {
                port
            } else {
                u32::from(rule.local_port)
            }
        }
        Ok(Err(_)) if stop.is_cancelled() => return Ok(None),
        Ok(Err(error)) => return Err(format!("SSH remote listen failed: {error}")),
        Err(_) => {
            // An unanswered global request can still create a listener. Closing
            // the SSH transport releases it even if we never learn the port.
            terminate(transport).await;
            return if stop.is_cancelled() {
                Ok(None)
            } else {
                Err("SSH remote listen timed out".into())
            };
        }
    };
    let Ok(port @ 1..) = u16::try_from(allocation) else {
        terminate(transport).await;
        return Err("SSH server did not return a valid remote listen port".into());
    };
    if stop.is_cancelled() {
        unbind(transport, &rule.bind_address, port).await;
        return Ok(None);
    }

    let key = (normalized(&rule.bind_address), port);
    let routes = &transport.remote_forwards;
    let (tx, rx) = mpsc::channel(CONNECTION_LIMIT);
    let registered = {
        use std::collections::hash_map::Entry;

        match routes.0.lock().unwrap().entry(key.clone()) {
            Entry::Vacant(route) => {
                route.insert(tx);
                true
            }
            Entry::Occupied(_) => false,
        }
    };
    if !registered {
        // An ambiguous server-side allocation cannot be individually cancelled.
        terminate(transport).await;
        return Err("The SSH server assigned a duplicate remote listener".into());
    }
    Ok(Some(Bound {
        source: Source::Remote(
            Registration {
                routes: Arc::clone(routes),
                key,
            },
            rx,
        ),
        port,
    }))
}

impl Bound {
    #[cfg(windows)]
    pub(super) async fn run_editor(
        self,
        transport: Arc<Transport>,
        address: String,
        editor: russh::server::Handle,
        stop: CancellationToken,
    ) {
        let Source::Remote(registration, mut incoming) = self.source else {
            return;
        };
        let mut disconnected = transport.disconnected.clone();
        let port = u32::from(self.port);
        let mut channels = JoinSet::new();
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                _ = disconnected.changed() => break,
                _ = channels.join_next(), if !channels.is_empty() => {},
                incoming = incoming.recv(), if channels.len() < CONNECTION_LIMIT => {
                    let Some(remote) = incoming else { break };
                    let address = address.clone();
                    let editor = editor.clone();
                    channels.spawn(async move {
                        if let Ok(Ok(local)) = timeout(OPEN_TIMEOUT,
                            editor.channel_open_forwarded_tcpip(address, port, remote.origin.0, remote.origin.1)).await {
                            remote.reply.accept().await;
                            let _ = copy_bidirectional(&mut local.into_stream(), &mut remote.channel.into_stream()).await;
                        }
                    });
                }
            }
        }
        drop(registration);
        channels.shutdown().await;
        unbind(&transport, &address, self.port).await;
    }

    pub(super) async fn run(
        self,
        transport: Arc<Transport>,
        rule: ListenerOptions,
        stop: CancellationToken,
    ) -> Result<(), String> {
        let mut pipes = JoinSet::new();
        let mut disconnected = transport.disconnected.clone();
        let result = match self.source {
            Source::Listener(listener, _control) => loop {
                tokio::select! {
                    biased;
                    _ = stop.cancelled() => break Ok(()),
                    _ = disconnected.changed() => break Err("SSH connection closed".into()),
                    _ = pipes.join_next(), if !pipes.is_empty() => {},
                    accepted = listener.accept(), if pipes.len() < CONNECTION_LIMIT => {
                        let (socket, peer) = match accepted {
                            Ok(value) => value,
                            Err(error) => break Err(message(error)),
                        };
                        let target = (rule.kind == ForwardType::Local)
                            .then(|| (rule.target_host.clone(), rule.target_port));
                        pipes.spawn(outgoing(socket, peer, Arc::clone(&transport), target, stop.clone()));
                    }
                }
            },
            Source::Remote(registration, mut incoming) => {
                let result = loop {
                    tokio::select! {
                        biased;
                        _ = stop.cancelled() => break Ok(()),
                        _ = disconnected.changed() => break Err("SSH connection closed".into()),
                        _ = pipes.join_next(), if !pipes.is_empty() => {},
                        Some(incoming) = incoming.recv(), if pipes.len() < CONNECTION_LIMIT => {
                            pipes.spawn(remote_pipe(incoming, rule.clone(), stop.clone()));
                        }
                    }
                };
                drop(registration);
                drop(incoming);
                unbind(&transport, &rule.bind_address, self.port).await;
                result
            }
        };
        stop.cancel();
        while pipes.join_next().await.is_some() {}
        result
    }
}

async fn terminate(transport: &Transport) {
    transport.abort.cancel();
    let _ = timeout(CLOSE_TIMEOUT, transport.disconnected.clone().changed()).await;
}

async fn unbind(transport: &Transport, address: &str, port: u16) {
    if !transport.connection.is_closed()
        && !matches!(
            timeout(
                CLOSE_TIMEOUT,
                transport
                    .connection
                    .cancel_tcpip_forward(address, u32::from(port))
            )
            .await,
            Ok(Ok(())),
        )
    {
        terminate(transport).await;
    }
}

async fn remote_pipe(incoming: Incoming, rule: ListenerOptions, stop: CancellationToken) {
    let mut local = tokio::select! {
        biased;
        _ = stop.cancelled() => return,
        result = timeout(OPEN_TIMEOUT, proxy::direct(&rule.target_host, rule.target_port)) => {
            let Ok(Ok(socket)) = result else { return };
            socket
        }
    };
    // Do not hold the SSH receive loop open while connecting to the destination.
    incoming.reply.accept().await;
    let mut remote = incoming.channel.into_stream();
    tokio::select! {
        biased;
        _ = stop.cancelled() => {},
        _ = copy_bidirectional(&mut local, &mut remote) => {},
    }
}

pub(in crate::ssh) async fn outgoing(
    mut socket: TcpStream,
    peer: SocketAddr,
    transport: Arc<Transport>,
    target: Option<(String, u16)>,
    stop: CancellationToken,
) {
    let dynamic = target.is_none();
    let (host, port) = if let Some(target) = target {
        target
    } else {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            request = timeout(OPEN_TIMEOUT, socks_target(&mut socket)) => {
                let Ok(Ok(request)) = request else { return };
                request
            }
        }
    };
    let open = transport.connection.channel_open_direct_tcpip(
        proxy::unbracket(&host),
        u32::from(port),
        peer.ip().to_string(),
        u32::from(peer.port()),
    );
    tokio::pin!(open);
    let channel = tokio::select! {
        biased;
        _ = stop.cancelled() => {
            match timeout(CLOSE_TIMEOUT, &mut open).await {
                Ok(Ok(channel)) => drop(channel.into_stream()),
                Ok(Err(_)) => {},
                Err(_) => terminate(&transport).await,
            }
            return;
        }
        result = timeout(OPEN_TIMEOUT, &mut open) => result,
    };
    let mut remote = match channel {
        Ok(Ok(channel)) => channel.into_stream(),
        result => {
            if result.is_err() {
                terminate(&transport).await;
            }
            if dynamic {
                let _ = socks_reply(&mut socket, 5).await;
            }
            return;
        }
    };
    if dynamic && socks_reply(&mut socket, 0).await.is_err() {
        return;
    }
    tokio::select! {
        biased;
        _ = stop.cancelled() => {},
        _ = copy_bidirectional(&mut socket, &mut remote) => {},
    }
}

async fn socks_reply(socket: &mut TcpStream, code: u8) -> io::Result<()> {
    socket.write_all(&[5, code, 0, 1, 0, 0, 0, 0, 0, 0]).await
}

async fn socks_target(socket: &mut TcpStream) -> io::Result<(String, u16)> {
    let mut greeting = [0; 2];
    socket.read_exact(&mut greeting).await?;
    if greeting[0] != 5 || greeting[1] == 0 {
        return Err(io::Error::other("Invalid SOCKS5 greeting"));
    }
    let mut methods = [0; 255];
    let methods = &mut methods[..usize::from(greeting[1])];
    socket.read_exact(methods).await?;
    if !methods.contains(&0) {
        socket.write_all(&[5, 255]).await?;
        return Err(io::Error::other(
            "SOCKS5 client requires an unsupported authentication method",
        ));
    }
    socket.write_all(&[5, 0]).await?;
    let mut request = [0; 4];
    socket.read_exact(&mut request).await?;
    let code = if request[0] != 5 || request[2] != 0 {
        1
    } else if request[1] != 1 {
        7
    } else {
        0
    };
    if code != 0 {
        socks_reply(socket, code).await?;
        return Err(io::Error::other("SOCKS5 expects a CONNECT request"));
    }
    let host = match request[3] {
        1 => {
            let mut bytes = [0; 4];
            socket.read_exact(&mut bytes).await?;
            Ipv4Addr::from(bytes).to_string()
        }
        4 => {
            let mut bytes = [0; 16];
            socket.read_exact(&mut bytes).await?;
            Ipv6Addr::from(bytes).to_string()
        }
        3 => {
            let length = usize::from(socket.read_u8().await?);
            let mut name = vec![0; length];
            socket.read_exact(&mut name).await?;
            String::from_utf8(name).unwrap_or_default()
        }
        _ => {
            socks_reply(socket, 8).await?;
            return Err(io::Error::other("Unsupported SOCKS5 address type"));
        }
    };
    let port = socket.read_u16().await?;
    if host.is_empty() || port == 0 || host.chars().any(char::is_control) {
        socks_reply(socket, 8).await?;
        return Err(io::Error::other("Invalid SOCKS5 destination"));
    }
    Ok((host, port))
}
