use std::sync::{Arc, OnceLock};
use std::{
    future::Future,
    io,
    pin::Pin,
    task::{Context, Poll},
};

use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio_util::sync::{CancellationToken, WaitForCancellationFutureOwned};

use crate::ssh::proxy::Stream;

pub(super) struct Abortable {
    stream: Box<dyn Stream>,
    read_cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
    write_cancelled: Pin<Box<WaitForCancellationFutureOwned>>,
    banner: Option<Banner>,
}

impl Abortable {
    pub(super) fn new(
        stream: Box<dyn Stream>,
        abort: &CancellationToken,
        software: Arc<OnceLock<String>>,
    ) -> Self {
        Self {
            stream,
            read_cancelled: Box::pin(abort.clone().cancelled_owned()),
            write_cancelled: Box::pin(abort.clone().cancelled_owned()),
            banner: Some(Banner {
                software,
                line: Vec::new(),
                remaining: 8192,
            }),
        }
    }
}

fn aborted() -> io::Error {
    io::Error::new(io::ErrorKind::ConnectionAborted, "SSH transport closed")
}

struct Banner {
    software: Arc<OnceLock<String>>,
    line: Vec<u8>,
    remaining: usize,
}

impl Banner {
    fn read(&mut self, bytes: &[u8]) -> bool {
        for &byte in bytes.iter().take(self.remaining) {
            self.remaining -= 1;
            if byte != b'\n' {
                self.line.push(byte);
                continue;
            }
            if let Ok(line) = std::str::from_utf8(&self.line)
                && let Some(software) = line
                    .strip_prefix("SSH-2.0-")
                    .or_else(|| line.strip_prefix("SSH-1.99-"))
            {
                if let Some(software) = software.split_whitespace().next() {
                    let _ = self.software.set(software.into());
                }
                return true;
            }
            self.line.clear();
        }
        self.remaining == 0
    }
}

impl AsyncRead for Abortable {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.read_cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(aborted()));
        }
        let before = buf.filled().len();
        let result = Pin::new(&mut self.stream).poll_read(cx, buf);
        if let Poll::Ready(Ok(())) = &result
            && self
                .banner
                .as_mut()
                .is_some_and(|banner| banner.read(&buf.filled()[before..]))
        {
            self.banner = None;
        }
        result
    }
}

impl AsyncWrite for Abortable {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bytes: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.write_cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut self.stream).poll_write(cx, bytes)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Err(aborted()));
        }
        Pin::new(&mut self.stream).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        if self.write_cancelled.as_mut().poll(cx).is_ready() {
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.stream).poll_shutdown(cx)
    }
}
