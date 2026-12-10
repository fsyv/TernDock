use std::io;

use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
    time::{Instant, sleep},
};

use super::{Command, GuestError, IDLE_TIMEOUT, Reader, Reply, WINDOW, Writer, failure};

const BYTE_LIMIT: usize = 512 * 1024 * 1024;

pub(super) async fn pump(
    socket: &mut (impl AsyncRead + AsyncWrite + Unpin),
    commands: &mut mpsc::Receiver<Command>,
    input: &mut Reader,
    output: &Writer,
    total: &mut usize,
    plain: bool,
) -> Result<Option<(Value, Reply)>, GuestError> {
    let (mut reader, mut writer) = tokio::io::split(socket);
    let mut buf = vec![0; WINDOW];
    let mut to_socket = Vec::new();
    let mut sent = 0;
    let mut to_guest = Vec::new();
    let idle = sleep(IDLE_TIMEOUT);
    tokio::pin!(idle);

    loop {
        tokio::select! {
            _ = &mut idle => return Err(failure(-32004, "Byte stream idle timeout")),
            _ = output.closed() => return Ok(None),
            command = commands.recv() => match command {
                Some(Command::Attach(reply)) => {
                    let _ = reply.send(Err(failure(-32009, "Byte stream is already attached")));
                }
                Some(Command::Upgrade(options, reply)) if plain && to_socket.is_empty() && to_guest.is_empty() && !input.has_pending_data() => {
                    if !reply.is_closed() {
                        return Ok(Some((options, reply)));
                    }
                }
                Some(Command::Upgrade(_, reply)) => {
                    let reason = if plain { "Cannot upgrade TLS while plaintext is pending" } else { "Byte stream is already encrypted with TLS" };
                    let _ = reply.send(Err(failure(-32009, reason)));
                }
                None => return Ok(None),
            },
            pending = input.read(), if to_socket.is_empty() => {
                let Some(pending) = pending? else { return Ok(None); };
                charge(total, pending.len())?;
                to_socket = pending;
                idle.as_mut().reset(Instant::now() + IDLE_TIMEOUT);
            }
            result = advance_write(&mut writer, &to_socket[sent..]), if !to_socket.is_empty() => {
                match result.map_err(transport_error)? {
                    Some(wrote) => sent += wrote,
                    None => { to_socket.clear(); sent = 0; }
                }
                idle.as_mut().reset(Instant::now() + IDLE_TIMEOUT);
            }
            result = reader.read(&mut buf), if to_guest.is_empty() => {
                let bytes = result.map_err(transport_error)?;
                if bytes == 0 {
                    output.finish().await?;
                    return Ok(None);
                }
                charge(total, bytes)?;
                to_guest.extend_from_slice(&buf[..bytes]);
                idle.as_mut().reset(Instant::now() + IDLE_TIMEOUT);
            }
            result = output.write(&to_guest), if !to_guest.is_empty() => {
                result?;
                to_guest.clear();
                idle.as_mut().reset(Instant::now() + IDLE_TIMEOUT);
            }
        }
    }
}

async fn advance_write(
    writer: &mut (impl AsyncWrite + Unpin),
    remaining: &[u8],
) -> io::Result<Option<usize>> {
    if remaining.is_empty() {
        writer.flush().await?;
        return Ok(None);
    }
    let bytes = writer.write(remaining).await?;
    if bytes == 0 {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(Some(bytes))
}

fn charge(total: &mut usize, bytes: usize) -> Result<(), GuestError> {
    *total += bytes;
    if *total > BYTE_LIMIT {
        return Err(failure(-32008, "Byte stream byte limit exceeded"));
    }
    Ok(())
}

fn transport_error(_: io::Error) -> GuestError {
    failure(-32014, "Byte stream transport failed")
}
