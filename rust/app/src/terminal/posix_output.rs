use std::io::{self, Read};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use tokio::sync::{mpsc, oneshot};

use super::{Session, decode, zmodem};

pub(super) struct Reader {
    input: JoinHandle<()>,
    finished: oneshot::Receiver<()>,
}

impl Reader {
    pub(super) fn start(
        app: tauri::AppHandle,
        session: Arc<Session>,
        id: String,
        mut reader: Box<dyn Read + Send>,
        start_sequence: Option<&'static str>,
    ) -> Self {
        let (send, receive) = mpsc::channel(4);
        let (done, finished) = oneshot::channel();
        let input = thread::spawn(move || {
            let mut buffer = [0; 8192];
            loop {
                match reader.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(size) => {
                        if send.blocking_send(buffer[..size].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
        });
        tauri::async_runtime::spawn(async move {
            if forward(app, &session, id, receive, start_sequence)
                .await
                .is_err()
            {
                session.request_close();
            }
            let _ = done.send(());
        });
        Self { input, finished }
    }

    pub(super) fn join(self) {
        let _ = self.input.join();
        let _ = self.finished.blocking_recv();
    }
}

async fn forward(
    app: tauri::AppHandle,
    terminal: &Arc<Session>,
    id: String,
    mut receive: mpsc::Receiver<Vec<u8>>,
    start_sequence: Option<&'static str>,
) -> Result<(), String> {
    let output = &terminal.output;
    if let Some(sequence) = start_sequence {
        output.send_async(sequence.into()).await?;
    }
    let mut modem = zmodem::Filter::new(app, Arc::clone(output), id, true);
    let mut wire = |bytes| terminal.write(bytes);
    let mut pending = None;
    let mut undecoded = Vec::new();

    loop {
        output.send_pending(&mut pending)?;
        if output.closed() {
            return Ok(());
        }
        let can_read = pending.is_none() && output.readable();
        let bytes = tokio::select! {
            chunk = receive.recv(), if can_read || modem.active() => {
                let Some(chunk) = chunk else { break };
                modem.consume(&chunk, &mut wire).await
            }
            _ = modem.wake(), if can_read || modem.active() => modem.tick(&mut wire).await,
            _ = output.changed() => continue,
        };
        undecoded.extend(bytes);
        let visible = decode(&mut undecoded, false);
        if !visible.is_empty() {
            pending.get_or_insert_with(String::new).push_str(&visible);
        }
    }
    undecoded.extend(modem.finish());
    let final_text = decode(&mut undecoded, true);
    if !final_text.is_empty() {
        pending
            .get_or_insert_with(String::new)
            .push_str(&final_text);
    }
    if let Some(pending) = pending {
        output.send_async(pending).await?;
    }
    Ok(())
}
