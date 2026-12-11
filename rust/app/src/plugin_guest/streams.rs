use std::{
    collections::HashMap,
    sync::{Arc, Mutex, Weak},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};

use super::runtime::Peer;

pub(super) const WINDOW: usize = 256 * 1024;
const STREAMS: usize = 128;
const QUEUE: usize = 256;

#[derive(Default)]
pub(super) struct Streams(Mutex<State>);

#[derive(Default)]
struct State {
    closed: bool,
    incoming: HashMap<String, Incoming>,
    outgoing: HashMap<String, Arc<Outbound>>,
}

struct Incoming {
    open: Option<oneshot::Sender<()>>,
    chunks: Option<mpsc::Sender<Result<Vec<u8>, String>>>,
    required_window: Option<usize>,
    window: usize,
    left: usize,
    sequence: u64,
    update: u64,
}

struct Outbound {
    window: usize,
    counters: Mutex<Counters>,
    changed: Notify,
    writing: tokio::sync::Mutex<()>,
}

struct Counters {
    left: usize,
    sequence: u64,
    update: u64,
    ended: bool,
    closed: bool,
}

pub(super) struct Reader {
    peer: Weak<Peer>,
    id: String,
    opened: Option<oneshot::Receiver<()>>,
    next: mpsc::Receiver<Result<Vec<u8>, String>>,
    previous: usize,
}

pub(super) struct Writer {
    peer: Weak<Peer>,
    id: String,
    state: Arc<Outbound>,
}

fn emit(peer: &Peer, frame: Value) -> Result<(), String> {
    peer.send(json!({"frame": frame}))
}

fn cancel(peer: &Peer, id: &str, sequence: u64) {
    let _ = emit(
        peer,
        json!({"streamId": id, "sequence": sequence.max(1), "kind": "cancel"}),
    );
}

impl Streams {
    pub(super) fn expect(peer: &Arc<Peer>, id: String) -> Result<Reader, String> {
        Self::expect_window(peer, id, None)
    }

    pub(super) fn expect_window(
        peer: &Arc<Peer>,
        id: String,
        required_window: Option<usize>,
    ) -> Result<Reader, String> {
        let mut state = peer.streams.0.lock().unwrap();
        reserve(&state, &id)?;
        let (opened, opening) = oneshot::channel();
        let (chunks, next) = mpsc::channel(QUEUE);
        state.incoming.insert(
            id.clone(),
            Incoming {
                open: Some(opened),
                chunks: Some(chunks),
                required_window,
                window: 0,
                left: 0,
                sequence: 0,
                update: 0,
            },
        );
        Ok(Reader {
            peer: Arc::downgrade(peer),
            id,
            opened: Some(opening),
            next,
            previous: 0,
        })
    }

    pub(super) fn open(peer: &Arc<Peer>, id: String) -> Result<Writer, String> {
        Self::open_window(peer, id, WINDOW)
    }

    pub(super) fn open_window(
        peer: &Arc<Peer>,
        id: String,
        window: usize,
    ) -> Result<Writer, String> {
        let mut streams = peer.streams.0.lock().unwrap();
        reserve(&streams, &id)?;
        let state = Arc::new(Outbound {
            window,
            counters: Mutex::new(Counters {
                left: window,
                sequence: 0,
                update: 0,
                ended: false,
                closed: false,
            }),
            changed: Notify::new(),
            writing: tokio::sync::Mutex::new(()),
        });
        emit(
            peer,
            json!({"streamId": id, "sequence": 0, "kind": "open", "windowBytes": window}),
        )?;
        streams.outgoing.insert(id.clone(), state.clone());
        Ok(Writer {
            peer: Arc::downgrade(peer),
            id,
            state,
        })
    }

    pub(super) fn close(&self) {
        let mut state = self.0.lock().unwrap();
        state.closed = true;
        state.incoming.clear();
        for (_, stream) in state.outgoing.drain() {
            stream.counters.lock().unwrap().closed = true;
            stream.changed.notify_waiters();
        }
    }

    pub(super) fn accept(&self, peer: &Peer, frame: &Value) {
        let Some(id) = frame["streamId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 128 && !id.contains('\0'))
        else {
            return;
        };
        let Some(sequence) = frame["sequence"].as_u64() else {
            return;
        };
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return;
        }
        let kind = frame["kind"].as_str().unwrap_or_default();
        if let Some(stream) = state.outgoing.get(id) {
            let mut counters = stream.counters.lock().unwrap();
            let remove = match kind {
                "cancel" => true,
                "windowUpdate" => {
                    let credit = frame["creditBytes"]
                        .as_u64()
                        .filter(|credit| (1..=stream.window as u64).contains(credit));
                    if let Some(credit) = credit.filter(|credit| {
                        sequence == counters.update
                            && counters.left + *credit as usize <= stream.window
                    }) {
                        counters.left += credit as usize;
                        counters.update += 1;
                        counters.ended && counters.left == stream.window
                    } else {
                        cancel(peer, id, counters.sequence + 1);
                        true
                    }
                }
                _ => true,
            };
            if remove {
                counters.closed = true;
            }
            stream.changed.notify_waiters();
            drop(counters);
            if remove {
                state.outgoing.remove(id);
            }
            return;
        }
        let Some(stream) = state.incoming.get_mut(id) else {
            if kind == "open" {
                cancel(peer, id, 1);
            }
            return;
        };
        if kind == "open" {
            if let Some(opened) = stream.open.take()
                && let Some(window) = frame["windowBytes"].as_u64().filter(|bytes| {
                    (1024..=WINDOW as u64).contains(bytes)
                        && sequence == 0
                        && stream
                            .required_window
                            .is_none_or(|window| *bytes as usize == window)
                })
            {
                stream.window = window as usize;
                stream.left = window as usize;
                stream.sequence = 1;
                if opened.send(()).is_ok() {
                    return;
                }
            }
        } else if stream.sequence > 0 && sequence == stream.sequence {
            stream.sequence += 1;
            match kind {
                "chunk" => {
                    let data = &frame["data"];
                    let size = data["byteLength"].as_u64();
                    if data["encoding"] == "base64"
                        && size.is_some_and(|size| size > 0 && size <= stream.left as u64)
                        && let Some(text) = data["value"]
                            .as_str()
                            .filter(|text| text.len() <= 4 * stream.left.div_ceil(3))
                        && let Ok(bytes) = STANDARD.decode(text)
                        && size == Some(bytes.len() as u64)
                    {
                        stream.left -= bytes.len();
                        if stream
                            .chunks
                            .as_ref()
                            .is_some_and(|queue| queue.try_send(Ok(bytes)).is_ok())
                        {
                            return;
                        }
                    }
                }
                "end" => {
                    stream.chunks.take();
                    return;
                }
                "error" | "cancel" => {
                    if let Some(queue) = stream.chunks.take() {
                        let _ = queue.try_send(Err("Plugin stream closed with an error".into()));
                    }
                    state.incoming.remove(id);
                    return;
                }
                _ => {}
            }
        }
        if let Some(queue) = stream.chunks.take() {
            let _ = queue.try_send(Err("Invalid plugin stream frame".into()));
        }
        cancel(peer, id, stream.update);
        state.incoming.remove(id);
    }
}

fn reserve(state: &State, id: &str) -> Result<(), String> {
    if state.closed
        || state.incoming.len() + state.outgoing.len() >= STREAMS
        || state.incoming.contains_key(id)
        || state.outgoing.contains_key(id)
    {
        Err("Plugin stream cannot be opened".into())
    } else {
        Ok(())
    }
}

impl Reader {
    pub(super) fn has_pending_data(&self) -> bool {
        !self.next.is_empty() || self.next.is_closed()
    }

    pub(super) async fn opened(&mut self) -> Result<(), String> {
        if let Some(opening) = self.opened.take() {
            opening
                .await
                .map_err(|_| "Plugin did not open the expected stream")?;
        }
        Ok(())
    }

    pub(super) async fn read(&mut self) -> Result<Option<Vec<u8>>, String> {
        if self.previous > 0 {
            let peer = self.peer.upgrade().ok_or("Plugin stream runtime closed")?;
            let mut state = peer.streams.0.lock().unwrap();
            if let Some(stream) = state.incoming.get_mut(&self.id) {
                stream.left += self.previous;
                emit(
                    &peer,
                    json!({"streamId": self.id, "sequence": stream.update, "kind": "windowUpdate", "creditBytes": self.previous}),
                )?;
                stream.update += 1;
            }
            self.previous = 0;
        }
        match self.next.recv().await.transpose()? {
            Some(bytes) => {
                self.previous = bytes.len();
                Ok(Some(bytes))
            }
            None => {
                if let Some(peer) = self.peer.upgrade() {
                    peer.streams.0.lock().unwrap().incoming.remove(&self.id);
                }
                Ok(None)
            }
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        if let Some(peer) = self.peer.upgrade()
            && let Some(stream) = peer.streams.0.lock().unwrap().incoming.remove(&self.id)
        {
            if stream.chunks.is_some() {
                cancel(&peer, &self.id, stream.update);
            } else if let Some(credit) = stream
                .window
                .checked_sub(stream.left)
                .filter(|credit| *credit > 0)
            {
                let _ = emit(
                    &peer,
                    json!({"streamId": self.id, "sequence": stream.update, "kind": "windowUpdate", "creditBytes": credit}),
                );
            }
        }
    }
}

impl Writer {
    pub(super) async fn closed(&self) {
        loop {
            let changed = self.state.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.state.counters.lock().unwrap().closed {
                return;
            }
            changed.await;
        }
    }

    pub(super) async fn write(&self, bytes: &[u8]) -> Result<(), String> {
        let _serial = self.state.writing.lock().await;
        let peer = self.peer.upgrade().ok_or("Plugin stream runtime closed")?;
        for chunk in bytes.chunks(self.state.window) {
            let send = async {
                loop {
                    let changed = self.state.changed.notified();
                    tokio::pin!(changed);
                    changed.as_mut().enable();
                    {
                        let mut state = self.state.counters.lock().unwrap();
                        if state.closed || state.ended {
                            return Err("Plugin stream is closed".into());
                        }
                        if state.left >= chunk.len() {
                            state.sequence += 1;
                            state.left -= chunk.len();
                            return emit(
                                &peer,
                                json!({"streamId": self.id, "sequence": state.sequence, "kind": "chunk",
                                "data": {"encoding": "base64", "value": STANDARD.encode(chunk), "byteLength": chunk.len()}}),
                            );
                        }
                    }
                    changed.await;
                }
            };
            tokio::time::timeout(Duration::from_secs(30), send)
                .await
                .map_err(|_| "Plugin stream write timed out")??;
        }
        Ok(())
    }

    pub(super) async fn finish(&self) -> Result<(), String> {
        let _serial = self.state.writing.lock().await;
        let peer = self.peer.upgrade().ok_or("Plugin stream runtime closed")?;
        let mut streams = peer.streams.0.lock().unwrap();
        let mut state = self.state.counters.lock().unwrap();
        if state.closed || state.ended {
            return Ok(());
        }
        state.ended = true;
        state.sequence += 1;
        emit(
            &peer,
            json!({"streamId": self.id, "sequence": state.sequence, "kind": "end"}),
        )?;
        if state.left == self.state.window {
            streams.outgoing.remove(&self.id);
        }
        Ok(())
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        if let Some(peer) = self.peer.upgrade() {
            let mut streams = peer.streams.0.lock().unwrap();
            let state = self.state.counters.lock().unwrap();
            if !state.ended && streams.outgoing.remove(&self.id).is_some() {
                cancel(&peer, &self.id, state.sequence + 1);
            }
        }
    }
}
