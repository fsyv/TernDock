mod detect;
mod files;
mod protocol;

use std::path::PathBuf;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};

use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow};
use tauri_plugin_dialog::DialogExt;
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use self::detect::{Detector, Direction};
use self::files::{Offer, Source};
pub(crate) use self::protocol::Wire;
use self::protocol::{DownloadUi, Progress, Transfer, message};
use super::{TerminalEvent, flow::OutputFlow};

const STALL_INTERVAL: Duration = Duration::from_secs(5);
const MAX_STALLS: u8 = 6;
const ABORT_SEQUENCE: &[u8] =
    b"\x18\x18\x18\x18\x18\x18\x18\x18\x18\x18\x08\x08\x08\x08\x08\x08\x08\x08\x08\x08";

#[derive(Default)]
pub(crate) struct Control(Mutex<State>);

#[derive(Default)]
struct State {
    active: Option<Arc<Job>>,
    queued: Option<(uuid::Uuid, Vec<Offer>)>,
    decision: Option<(uuid::Uuid, oneshot::Sender<Decision>)>,
    closed: bool,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum OverwriteAction {
    Overwrite,
    Skip,
    Cancel,
}

struct Decision {
    action: OverwriteAction,
    apply_to_rest: bool,
}

#[derive(Default)]
struct Job {
    cancelled: CancellationToken,
    interrupt: AtomicBool,
}

impl Control {
    fn begin(&self, direction: Direction) -> Option<(Arc<Job>, Option<Vec<Offer>>)> {
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return None;
        }
        let job = Arc::new(Job::default());
        state.active = Some(Arc::clone(&job));
        let files = (direction == Direction::Upload)
            .then(|| state.queued.take().map(|(_, files)| files))
            .flatten();
        Some((job, files))
    }

    fn finish(&self) {
        let mut state = self.0.lock().unwrap();
        state.active = None;
        state.decision = None;
    }

    pub(crate) fn shutdown(&self) {
        let mut state = self.0.lock().unwrap();
        state.closed = true;
        state.queued = None;
        state.decision = None;
        if let Some(job) = &state.active {
            job.cancelled.cancel();
        }
    }

    pub(crate) fn blocks(&self, bytes: &[u8]) -> bool {
        let active = self.0.lock().unwrap().active.clone();
        if let Some(job) = active {
            if bytes == b"\x03" {
                job.interrupt.store(true, Ordering::Relaxed);
                job.cancelled.cancel();
            }
            return true;
        }
        false
    }

    pub(crate) fn cancel(&self, interrupt: bool) -> bool {
        let mut state = self.0.lock().unwrap();
        let queued = state.queued.take().is_some();
        if let Some(job) = &state.active {
            if interrupt {
                job.interrupt.store(true, Ordering::Relaxed);
            }
            job.cancelled.cancel();
            return false;
        }
        queued
    }

    pub(crate) fn busy(&self) -> bool {
        let state = self.0.lock().unwrap();
        state.active.is_some() || state.queued.is_some()
    }

    pub(crate) fn queue(&self, files: Vec<DroppedFile>) -> Result<uuid::Uuid, String> {
        let offers = files
            .into_iter()
            .map(DroppedFile::offer)
            .collect::<Result<Vec<_>, _>>()?;
        if offers.is_empty() {
            return Err("No readable files to upload".into());
        }
        let mut state = self.0.lock().unwrap();
        if state.closed {
            return Err("The terminal has closed".into());
        }
        if state.active.is_some() || state.queued.is_some() {
            return Err("ZMODEM transfer already in progress".into());
        }
        let id = uuid::Uuid::new_v4();
        state.queued = Some((id, offers));
        Ok(id)
    }

    pub(crate) fn remove_queued(&self, id: uuid::Uuid) -> bool {
        let mut state = self.0.lock().unwrap();
        if state
            .queued
            .as_ref()
            .is_some_and(|(queued, _)| *queued == id)
        {
            state.queued = None;
            return true;
        }
        false
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DroppedFile {
    path: Option<PathBuf>,
    name: String,
    remote_name: Option<String>,
    data: Option<String>,
}

impl DroppedFile {
    fn offer(self) -> Result<Offer, String> {
        let name =
            files::file_name(self.remote_name.as_deref().unwrap_or(&self.name)).map_err(message)?;
        let source = if let Some(path) = self.path.filter(|path| !path.as_os_str().is_empty()) {
            Source::Path(path)
        } else if let Some(data) = self.data {
            Source::Bytes(STANDARD.decode(data).map_err(message)?)
        } else {
            return Err("No source for the dropped file".into());
        };
        Ok(Offer {
            name,
            source,
            replacement: None,
        })
    }
}

struct Ui {
    app: tauri::AppHandle,
    flow: Arc<OutputFlow>,
    id: String,
}

impl Ui {
    fn emit(&self, name: &str, fields: Value) {
        emit(&self.flow, &self.id, name, fields);
    }

    fn window(&self) -> Result<WebviewWindow, String> {
        self.app
            .state::<crate::app_lock::AppLock>()
            .require_unlocked()?;
        self.app
            .get_webview_window(&self.flow.destination_label())
            .ok_or_else(|| "Terminal window closed".into())
    }

    async fn files(&self) -> Result<Vec<Offer>, String> {
        let window = self.window()?;
        let (reply, result) = oneshot::channel();
        window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Select files to upload (ZMODEM)")
            .pick_files(|files| {
                let _ = reply.send(files);
            });
        let paths = result.await.map_err(message)?.ok_or("Transfer cancelled")?;
        paths
            .into_iter()
            .map(|path| {
                let path = path.into_path().map_err(message)?;
                let name = files::file_name(
                    &path
                        .file_name()
                        .ok_or("Invalid ZMODEM file path")?
                        .to_string_lossy(),
                )
                .map_err(message)?;
                Ok(Offer {
                    name,
                    source: Source::Path(path),
                    replacement: None,
                })
            })
            .collect()
    }

    async fn confirm_overwrite(&self, filename: &str) -> Result<Decision, String> {
        let request_id = uuid::Uuid::new_v4();
        let (reply, answer) = oneshot::channel();
        {
            let mut state = self.flow.zmodem.0.lock().unwrap();
            if state.closed || state.active.is_none() {
                return Err("Transfer cancelled".into());
            }
            state.decision = Some((request_id, reply));
        }
        self.flow
            .event(TerminalEvent::ZmodemOverwrite {
                session_id: self.id.clone(),
                request_id,
                filename: filename.to_owned(),
            })
            .map_err(message)?;
        let decision = tokio::time::timeout(Duration::from_secs(120), answer).await;
        let mut state = self.flow.zmodem.0.lock().unwrap();
        if state
            .decision
            .as_ref()
            .is_some_and(|(pending, _)| *pending == request_id)
        {
            state.decision = None;
        }
        match decision {
            Ok(Ok(decision)) => Ok(decision),
            Ok(Err(_)) => Err("Transfer cancelled".into()),
            Err(_) => Ok(Decision {
                action: OverwriteAction::Skip,
                apply_to_rest: false,
            }),
        }
    }

    async fn prepare_files(&self, files: Vec<Offer>) -> Result<Vec<Offer>, String> {
        if self.flow.protocol() != "start_ssh" {
            return Ok(files);
        }
        let window = self.window()?;
        let names = files
            .iter()
            .map(|file| file.name.as_str())
            .collect::<Vec<_>>();
        let conflicts = crate::ssh::zmodem::find_conflicts(&window, &self.id, &names).await;
        let mut remaining = None;
        let mut selected = Vec::with_capacity(files.len());
        for mut file in files {
            if let Some(conflict) = conflicts.get(&file.name) {
                let action = match remaining {
                    Some(action) => action,
                    None => {
                        let decision = self.confirm_overwrite(&file.name).await?;
                        if decision.apply_to_rest {
                            remaining = Some(decision.action);
                        }
                        decision.action
                    }
                };
                match action {
                    OverwriteAction::Overwrite => file.replacement = Some(conflict.clone()),
                    OverwriteAction::Skip => continue,
                    OverwriteAction::Cancel => return Err("Transfer cancelled".into()),
                }
            }
            selected.push(file);
        }
        Ok(selected)
    }
}

impl DownloadUi for Ui {
    async fn directory(&self) -> Result<PathBuf, String> {
        let window = self.window()?;
        let (reply, result) = oneshot::channel();
        window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Select download directory (ZMODEM)")
            .pick_folder(|path| {
                let _ = reply.send(path);
            });
        result
            .await
            .map_err(message)?
            .ok_or("Transfer cancelled")?
            .into_path()
            .map_err(message)
    }

    fn progress(&self, update: &Progress<'_>) {
        self.emit("progress", json!({
            "transferType": direction_name(update.direction), "filename": update.name,
            "transferred": update.transferred, "total": update.total, "fileIndex": update.index,
            "fileCount": update.count.map_or(-1, |count| count as i64), "finalizing": update.finalizing,
        }));
    }
}

fn emit(flow: &OutputFlow, id: &str, name: &str, mut fields: Value) {
    fields["type"] = json!(name);
    fields["sessionId"] = json!(id);
    let _ = flow.event(TerminalEvent::Zmodem { payload: fields });
}

fn direction_name(direction: Direction) -> &'static str {
    match direction {
        Direction::Download => "download",
        Direction::Upload => "upload",
    }
}

pub(crate) struct Filter {
    ui: Ui,
    detector: Detector,
    fragment_deadline: Option<tokio::time::Instant>,
    active: Option<Active>,
    trailer: Trailer,
    ignore_detection_until: Option<Instant>,
    streaming: bool,
}

struct Active {
    direction: Direction,
    transfer: Transfer,
    job: Arc<Job>,
    deadline: tokio::time::Instant,
    stalled: u8,
    cans: usize,
}

#[derive(Default)]
struct Trailer {
    waiting: bool,
    expect_oo: bool,
    seen_o: bool,
}

impl Trailer {
    fn strip<'a>(&mut self, mut bytes: &'a [u8], terminal: &mut Vec<u8>) -> &'a [u8] {
        if !self.waiting {
            return bytes;
        }
        if !self.seen_o {
            let offset = bytes
                .iter()
                .position(|byte| !matches!(byte, b'\r' | b'\n' | 0x8a | 0x11))
                .unwrap_or(bytes.len());
            bytes = &bytes[offset..];
        }
        if self.expect_oo && !self.seen_o && bytes.first() == Some(&b'O') {
            self.seen_o = true;
            bytes = &bytes[1..];
        }
        if bytes.is_empty() {
            return bytes;
        }
        if self.seen_o {
            if bytes.first() == Some(&b'O') {
                bytes = &bytes[1..];
            } else {
                terminal.push(b'O');
            }
        }
        *self = Self::default();
        bytes
    }
}

impl Filter {
    pub(crate) fn new(
        app: tauri::AppHandle,
        flow: Arc<OutputFlow>,
        id: String,
        streaming: bool,
    ) -> Self {
        Self {
            ui: Ui { app, flow, id },
            detector: Detector::default(),
            fragment_deadline: None,
            active: None,
            trailer: Trailer::default(),
            ignore_detection_until: None,
            streaming,
        }
    }

    pub(crate) fn active(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn wake(&self) -> impl Future<Output = ()> + Send + use<> {
        let active = self
            .active
            .as_ref()
            .map(|active| (active.job.cancelled.clone(), active.deadline));
        let fragment_deadline = self.fragment_deadline;
        async move {
            if let Some((cancelled, deadline)) = active {
                tokio::select! { _ = cancelled.cancelled() => {}, _ = tokio::time::sleep_until(deadline) => {} }
            } else if let Some(deadline) = fragment_deadline {
                tokio::time::sleep_until(deadline).await;
            } else {
                std::future::pending::<()>().await;
            }
        }
    }

    pub(crate) async fn tick(&mut self, wire: &mut impl Wire) -> Vec<u8> {
        let Some(active) = self.active.as_mut() else {
            self.fragment_deadline = None;
            return self.detector.finish();
        };
        let result = if active.job.cancelled.is_cancelled() {
            Err("Transfer cancelled".into())
        } else {
            active.stalled += 1;
            active.deadline = tokio::time::Instant::now() + STALL_INTERVAL;
            if active.stalled >= MAX_STALLS {
                Err("ZMODEM transfer timed out".into())
            } else {
                match active.transfer.timeout() {
                    Ok(()) => self.pump(&mut &[][..], wire).await,
                    Err(error) => Err(error),
                }
            }
        };
        if let Err(error) = result {
            self.abort(wire, &error).await;
        }
        Vec::new()
    }

    pub(crate) async fn consume(&mut self, bytes: &[u8], wire: &mut impl Wire) -> Vec<u8> {
        let mut output = Vec::new();
        let mut incoming = bytes;
        let pending;
        if self.active.is_none() {
            let suppress_cancel = self
                .ignore_detection_until
                .is_some_and(|until| Instant::now() < until);
            if suppress_cancel {
                let visible = incoming
                    .iter()
                    .position(|byte| !matches!(byte, 0x18 | 0x08 | 0x11))
                    .unwrap_or(incoming.len());
                incoming = &incoming[visible..];
            }
            incoming = self.trailer.strip(incoming, &mut output);
            let result = self.detector.scan(incoming, &mut output);
            self.fragment_deadline = self
                .detector
                .pending_timeout()
                .map(|delay| tokio::time::Instant::now() + delay);
            let Some((direction, first)) = result else {
                return output;
            };
            if suppress_cancel {
                return output;
            }
            let Some((job, queued)) = self.ui.flow.zmodem.begin(direction) else {
                output.extend(first);
                return output;
            };
            self.ui
                .emit("detect", json!({"transferType": direction_name(direction)}));
            let transfer = tokio::select! {
                biased;
                _ = job.cancelled.cancelled() => Err("Transfer cancelled".into()),
                result = self.prepare(direction, queued) => result,
            };
            let transfer = match transfer {
                Ok(transfer) => transfer,
                Err(error) => {
                    self.recover(wire, &error, true).await;
                    return output;
                }
            };
            self.active = Some(Active {
                direction,
                transfer,
                job,
                deadline: tokio::time::Instant::now() + STALL_INTERVAL,
                stalled: 0,
                cans: 0,
            });
            pending = first;
            incoming = &pending;
        }

        if let Some(active) = self.active.as_mut() {
            active.deadline = tokio::time::Instant::now() + STALL_INTERVAL;
            active.stalled = 0;
            for (index, byte) in incoming.iter().enumerate() {
                active.cans = if *byte == 0x18 { active.cans + 1 } else { 0 };
                if active.cans == 5 {
                    self.abort(wire, "Transfer cancelled by the remote peer")
                        .await;
                    let rest = &incoming[index + 1..];
                    let end = rest
                        .iter()
                        .position(|byte| !matches!(byte, 0x18 | 0x08 | 0x11))
                        .unwrap_or(rest.len());
                    output.extend_from_slice(&rest[end..]);
                    return output;
                }
            }
        }
        match self.pump(&mut incoming, wire).await {
            Ok(()) if self.active.is_none() => {
                let rest = self.trailer.strip(incoming, &mut output);
                output.extend_from_slice(rest);
            }
            Ok(()) => {}
            Err(error) => self.abort(wire, &error).await,
        }
        output
    }

    async fn prepare(
        &self,
        direction: Direction,
        files: Option<Vec<Offer>>,
    ) -> Result<Transfer, String> {
        match direction {
            Direction::Download => Transfer::receive(self.streaming),
            Direction::Upload => {
                let files = match files {
                    Some(files) => files,
                    None => {
                        let files = self.ui.files().await?;
                        if files.is_empty() {
                            return Err("Transfer cancelled".into());
                        }
                        self.ui.prepare_files(files).await?
                    }
                };
                Transfer::send(files, &self.ui).await
            }
        }
    }

    async fn pump(&mut self, input: &mut &[u8], wire: &mut impl Wire) -> Result<(), String> {
        let Some(active) = self.active.as_mut() else {
            return Ok(());
        };
        let finished = tokio::select! {
            biased;
            _ = active.job.cancelled.cancelled() => return Err("Transfer cancelled".into()),
            result = active.transfer.pump(input, wire, &self.ui) => result?,
        };
        if finished {
            self.trailer = Trailer {
                waiting: true,
                expect_oo: active.direction == Direction::Download,
                seen_o: false,
            };
            self.active = None;
            self.ui.flow.zmodem.finish();
            self.ui.emit("complete", json!({}));
        }
        Ok(())
    }

    async fn abort(&mut self, wire: &mut impl Wire, error: &str) {
        let mut interrupt = true;
        if let Some(active) = self.active.take() {
            interrupt = !active.job.cancelled.is_cancelled()
                || active.job.interrupt.load(Ordering::Relaxed);
        }
        self.recover(wire, error, interrupt).await;
    }

    async fn recover(&mut self, wire: &mut impl Wire, error: &str, interrupt: bool) {
        self.ignore_detection_until = Some(Instant::now() + Duration::from_secs(1));
        let _ =
            tokio::time::timeout(Duration::from_secs(2), wire.send(ABORT_SEQUENCE.to_vec())).await;
        if interrupt {
            let _ = tokio::time::timeout(Duration::from_secs(2), wire.send(vec![3])).await;
        }
        self.ui.flow.zmodem.finish();
        self.ui.emit("error", json!({"error": error}));
    }

    pub(crate) fn finish(&mut self) -> Vec<u8> {
        let mut rest = self.detector.finish();
        if self.trailer.seen_o {
            rest.push(b'O');
        }
        rest
    }
}

impl Drop for Filter {
    fn drop(&mut self) {
        self.ui.flow.zmodem.finish();
    }
}

async fn terminal_input(
    window: WebviewWindow,
    flow: &OutputFlow,
    id: String,
    bytes: Vec<u8>,
) -> Result<(), String> {
    match flow.protocol() {
        "start_telnet" | "start_serial" => {
            crate::stream_terminal::write_stream(window, id, bytes, false, true, None).await
        }
        _ => super::write_local(window, id, bytes).await,
    }
}

#[tauri::command]
pub async fn start_zmodem_upload(
    window: WebviewWindow,
    session_id: String,
    files: Vec<DroppedFile>,
    upload_command: Option<String>,
) -> Result<(), String> {
    window
        .state::<crate::app_lock::AppLock>()
        .require_unlocked()?;
    let output = super::flow::for_session(window.app_handle(), window.label(), &session_id)
        .filter(|output| {
            matches!(
                output.protocol(),
                "start_ssh" | "start_telnet" | "start_serial"
            ) || cfg!(unix)
                && matches!(output.protocol(), "start_local" | "start_mosh" | "start_et")
        })
        .ok_or("ZMODEM upload is not available for this session")?;
    let selection = output.zmodem.queue(files)?;
    let command = upload_command
        .filter(|command| !command.is_empty())
        .unwrap_or_else(|| "rz -y\r".into());
    if let Err(error) = terminal_input(
        window.clone(),
        &output,
        session_id.clone(),
        command.into_bytes(),
    )
    .await
    {
        output.zmodem.remove_queued(selection);
        return Err(error);
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(15)).await;
        if output.zmodem.remove_queued(selection) {
            let label = output.destination_label();
            if let Some(window) = app.get_webview_window(&label)
                && super::flow::for_session(&app, &label, &session_id)
                    .is_some_and(|current| Arc::ptr_eq(&current, &output))
            {
                let _ = terminal_input(window, &output, session_id.clone(), vec![3]).await;
                emit(
                    &output,
                    &session_id,
                    "error",
                    json!({"error": "ZMODEM receiver did not start"}),
                );
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn cancel_zmodem(window: WebviewWindow, session_id: String, interrupt: Option<bool>) {
    if let Some(output) = super::flow::for_session(window.app_handle(), window.label(), &session_id)
    {
        let interrupt = interrupt.unwrap_or(true);
        if output.zmodem.cancel(interrupt) {
            if interrupt {
                let _ = terminal_input(window, &output, session_id.clone(), vec![3]).await;
            }
            emit(
                &output,
                &session_id,
                "error",
                json!({"error": "Transfer cancelled"}),
            );
        }
    }
}

#[tauri::command]
pub fn respond_zmodem_overwrite(
    window: WebviewWindow,
    session_id: String,
    request_id: uuid::Uuid,
    action: OverwriteAction,
    apply_to_rest: bool,
) {
    if let Some(output) = super::flow::for_session(window.app_handle(), window.label(), &session_id)
    {
        let mut state = output.zmodem.0.lock().unwrap();
        if state
            .decision
            .as_ref()
            .is_some_and(|(pending, _)| *pending == request_id)
            && let Some((_, reply)) = state.decision.take()
        {
            let _ = reply.send(Decision {
                action,
                apply_to_rest,
            });
        }
    }
}
