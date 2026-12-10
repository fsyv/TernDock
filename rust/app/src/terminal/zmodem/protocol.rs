use std::collections::VecDeque;
use std::future::Future;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use zmodem2::{Action, Event, Receiver, Sender};

use super::detect::Direction;
use super::files::{self, Download, Offer, Upload};

#[cfg(test)]
mod tests;

pub(crate) trait Wire: Send {
    fn send(&mut self, bytes: Vec<u8>) -> impl Future<Output = Result<(), String>> + Send;
}

impl<F, Fut> Wire for F
where
    F: FnMut(Vec<u8>) -> Fut + Send,
    Fut: Future<Output = Result<(), String>> + Send,
{
    fn send(&mut self, bytes: Vec<u8>) -> impl Future<Output = Result<(), String>> + Send {
        self(bytes)
    }
}

pub(super) trait DownloadUi: Sync {
    fn directory(&self) -> impl Future<Output = Result<PathBuf, String>> + Send;
    fn progress(&self, update: &Progress<'_>);
}

pub(super) struct Progress<'a> {
    pub(super) direction: Direction,
    pub(super) name: &'a str,
    pub(super) transferred: u32,
    pub(super) total: u32,
    pub(super) index: usize,
    pub(super) count: Option<usize>,
    pub(super) finalizing: bool,
}

pub(super) fn message(error: impl std::fmt::Display) -> String {
    error.to_string()
}

pub(super) enum Transfer {
    Receive(Box<Receive>),
    Send(Box<SendFiles>),
}

pub(super) struct Receive {
    receiver: Receiver,
    directory: Option<PathBuf>,
    current: Option<Download>,
    index: usize,
    progress: ProgressClock,
}

pub(super) struct SendFiles {
    sender: Sender,
    queued: VecDeque<Offer>,
    current: Option<Upload>,
    buffer: Vec<u8>,
    index: usize,
    count: usize,
    rejected: Vec<String>,
    progress: ProgressClock,
}

#[derive(Default)]
struct ProgressClock(Option<Instant>);

impl ProgressClock {
    fn report(&mut self, ui: &impl DownloadUi, update: Progress<'_>, force: bool) {
        let now = Instant::now();
        if force
            || self
                .0
                .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(100))
        {
            ui.progress(&update);
            self.0 = Some(now);
        }
    }
}

impl Transfer {
    pub(super) fn receive(streaming: bool) -> Result<Self, String> {
        let mut receiver = if streaming {
            Receiver::with_flow_control(0, true)
        } else {
            Receiver::new()
        }
        .map_err(message)?;
        receiver.set_manual_file_accept(true);
        Ok(Self::Receive(Box::new(Receive {
            receiver,
            directory: None,
            current: None,
            index: 0,
            progress: ProgressClock::default(),
        })))
    }

    pub(super) async fn send(offers: Vec<Offer>, ui: &impl DownloadUi) -> Result<Self, String> {
        let sender = Sender::new().map_err(message)?;
        let mut transfer = Box::new(SendFiles {
            sender,
            count: offers.len(),
            queued: offers.into(),
            current: None,
            buffer: Vec::new(),
            index: 0,
            rejected: Vec::new(),
            progress: ProgressClock::default(),
        });
        transfer.next(ui).await?;
        Ok(Self::Send(transfer))
    }

    pub(super) async fn pump(
        &mut self,
        input: &mut &[u8],
        wire: &mut impl Wire,
        ui: &impl DownloadUi,
    ) -> Result<bool, String> {
        match self {
            Self::Receive(transfer) => transfer.pump(input, wire, ui).await,
            Self::Send(transfer) => transfer.pump(input, wire, ui).await,
        }
    }

    pub(super) fn timeout(&mut self) -> Result<(), String> {
        match self {
            Self::Receive(transfer) => transfer.receiver.timeout(),
            Self::Send(transfer) => transfer.sender.timeout(),
        }
        .map_err(message)
    }
}

impl Receive {
    async fn pump(
        &mut self,
        input: &mut &[u8],
        wire: &mut impl Wire,
        ui: &impl DownloadUi,
    ) -> Result<bool, String> {
        let mut finished = false;
        loop {
            match self.receiver.poll() {
                Action::WriteWire(bytes) => {
                    let size = bytes.len();
                    wire.send(bytes.to_vec()).await?;
                    self.receiver.wire_written(size);
                }
                Action::WriteFile(bytes) => {
                    let length = bytes.len();
                    let file = self
                        .current
                        .as_mut()
                        .ok_or("ZMODEM download has no destination")?;
                    file.write(bytes).await.map_err(message)?;
                    self.receiver.file_written(length).map_err(message)?;
                    self.report(ui, false);
                }
                Action::Event(Event::FileStarted(info)) => {
                    let size = info.size.map_or(0, |size| size.get());
                    let name =
                        files::file_name(&String::from_utf8_lossy(info.name)).map_err(message)?;
                    if self.directory.is_none() {
                        self.directory = Some(ui.directory().await?);
                    }
                    let directory = self.directory.as_deref().ok_or("Transfer cancelled")?;
                    self.current = Some(Download::new(directory, name, size).map_err(message)?);
                    self.report(ui, true);
                    self.receiver.accept_file_at(0).map_err(message)?;
                }
                Action::Event(Event::FileCompleted) => {
                    self.report(ui, true);
                    let file = self
                        .current
                        .take()
                        .ok_or("ZMODEM download has no pending file")?;
                    file.commit().await.map_err(message)?;
                    self.index += 1;
                }
                Action::Event(Event::SessionCompleted) => finished = true,
                Action::Event(Event::Aborted) => {
                    return Err("Transfer cancelled by the sender".into());
                }
                Action::Idle if finished => return Ok(true),
                Action::Idle if input.is_empty() => return Ok(false),
                Action::Idle => {
                    let count = self.receiver.submit_wire(input).map_err(message)?;
                    if count == 0 {
                        return Err("ZMODEM receiver could not consume the next frame".into());
                    }
                    *input = &input[count..];
                }
                _ => return Err("Unexpected ZMODEM download action".into()),
            }
        }
    }

    fn report(&mut self, ui: &impl DownloadUi, force: bool) {
        if let Some(file) = self.current.as_ref() {
            self.progress.report(
                ui,
                Progress {
                    direction: Direction::Download,
                    name: &file.name,
                    transferred: file.transferred,
                    total: file.size,
                    index: self.index,
                    count: None,
                    finalizing: false,
                },
                force,
            );
        }
    }
}

impl SendFiles {
    async fn next(&mut self, ui: &impl DownloadUi) -> Result<(), String> {
        if let Some(offer) = self.queued.pop_front() {
            let file = Upload::open(offer).await.map_err(message)?;
            self.sender.start_file(file.info()).map_err(message)?;
            self.current = Some(file);
            self.report(ui, true, false);
        } else {
            self.sender.finish().map_err(message)?;
        }
        Ok(())
    }

    async fn pump(
        &mut self,
        input: &mut &[u8],
        wire: &mut impl Wire,
        ui: &impl DownloadUi,
    ) -> Result<bool, String> {
        let mut finished = false;
        loop {
            match self.sender.poll() {
                Action::WriteWire(bytes) => {
                    let size = bytes.len();
                    // zmodem2 reports FileCompleted for both ZRINIT after ZEOF
                    // and a receiver that skipped the offer before requesting data.
                    if (bytes.starts_with(b"*\x18C\x0b") || bytes.starts_with(b"*\x18C\x18K"))
                        && let Some(file) = self.current.as_mut()
                    {
                        file.sent_eof = true;
                        file.transferred = file.size;
                    }
                    wire.send(bytes.to_vec()).await?;
                    self.sender.wire_written(size);
                }
                Action::ReadFile { offset, max_len } => {
                    let file = self.current.as_mut().ok_or("ZMODEM upload has no file")?;
                    file.read(offset.get(), max_len, &mut self.buffer)
                        .await
                        .map_err(message)?;
                    self.sender.submit_file(&self.buffer).map_err(message)?;
                    self.report(ui, false, false);
                }
                Action::Event(Event::FileCompleted) => {
                    self.report(ui, true, self.queued.is_empty());
                    let mut file = self
                        .current
                        .take()
                        .ok_or("ZMODEM upload has no pending file")?;
                    if !file.sent_eof {
                        self.rejected.push(file.name);
                    } else if let Some(replacement) = file.replacement.take() {
                        replacement.publish(file.size).await?;
                    }
                    self.index += 1;
                    self.next(ui).await?;
                }
                Action::Event(Event::SessionCompleted) => finished = true,
                Action::Event(Event::Aborted) => {
                    return Err("Transfer cancelled by the receiver".into());
                }
                Action::Idle if finished && self.rejected.is_empty() => return Ok(true),
                Action::Idle if finished => {
                    return Err(format!(
                        "The remote receiver skipped {}",
                        self.rejected.join(", ")
                    ));
                }
                Action::Idle if input.is_empty() => return Ok(false),
                Action::Idle => {
                    let count = self.sender.submit_wire(input).map_err(message)?;
                    if count == 0 {
                        return Err("ZMODEM sender could not consume the next frame".into());
                    }
                    *input = &input[count..];
                }
                _ => return Err("Unexpected ZMODEM upload action".into()),
            }
        }
    }

    fn report(&mut self, ui: &impl DownloadUi, force: bool, finalizing: bool) {
        if let Some(file) = self.current.as_ref() {
            self.progress.report(
                ui,
                Progress {
                    direction: Direction::Upload,
                    name: &file.name,
                    transferred: file.transferred,
                    total: file.size,
                    index: self.index,
                    count: Some(self.count),
                    finalizing,
                },
                force,
            );
        }
    }
}
