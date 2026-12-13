mod auth;
mod input;
mod layout;
mod wire;

use std::{sync::Arc, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use serde_json::json;
use tokio::{
    io::{AsyncWrite, AsyncWriteExt},
    sync::mpsc,
    time::{Instant, MissedTickBehavior, interval, timeout},
};
use tokio_tungstenite::tungstenite::Message;
use vnc_core::{
    clipboard::{self, ClipboardState},
    proto::{
        messages::{self as rfb, CutTextPayload, Screen, fence_flags},
        pseudo::PseudoRect,
    },
    types::{DecodedRect, PixelFormat, Rect, RectPayload, encoding as enc},
};

use super::{CERT_TIMEOUT, Config, Session, Socket, display, rdp};
use input::Input;
use wire::{Counts, Event, Meter};

const PIXEL: PixelFormat = PixelFormat::bgra8888();
const SCREEN_LAYOUT: u8 = 0x0d;

#[derive(Default, Serialize, PartialEq, Eq, Clone, Copy)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    extended_desktop_size: bool,
    unicode_clipboard: bool,
    extended_clipboard: bool,
    qemu_extended_key_event: bool,
    continuous_updates: bool,
    fence: bool,
    xvp: bool,
}

fn encodings(quality: Option<&str>, config: &Config) -> Vec<i32> {
    let mut list = vec![
        enc::TIGHT,
        enc::TIGHT_PNG,
        enc::ZRLE,
        enc::TRLE,
        enc::COPY_RECT,
        enc::HEXTILE,
        enc::ZLIB,
        enc::RAW,
        enc::PSEUDO_DESKTOP_SIZE,
        enc::PSEUDO_EXTENDED_DESKTOP_SIZE,
        enc::PSEUDO_DESKTOP_NAME,
        enc::PSEUDO_CURSOR,
        enc::PSEUDO_CURSOR_WITH_ALPHA,
        enc::PSEUDO_X_CURSOR,
        enc::PSEUDO_VMWARE_CURSOR,
        enc::PSEUDO_EXTENDED_CLIPBOARD,
        enc::PSEUDO_QEMU_EXT_KEY_EVENT,
        enc::PSEUDO_CONTINUOUS_UPDATES,
        enc::PSEUDO_FENCE,
        wire::XVP,
        enc::PSEUDO_LAST_RECT,
    ];
    let (jpeg, compression) = match quality {
        Some("low") => (Some(3), 7),
        Some("medium") => (Some(6), 5),
        Some("high") => (Some(9), 2),
        Some("lossless") => (None, 6),
        _ => (
            Some(config.vnc_quality.unwrap_or(8).clamp(0, 9) as u8),
            config.vnc_compression_level.unwrap_or(3).clamp(0, 9) as u8,
        ),
    };
    list.extend(jpeg.map(enc::jpeg_quality));
    list.push(enc::compression_level(compression));
    list
}

fn frame(opcode: u8, header: &[u16], data: &[u8]) -> Message {
    let mut bytes = Vec::with_capacity(1 + header.len() * 2 + data.len());
    bytes.push(opcode);
    for value in header {
        bytes.extend_from_slice(&value.to_be_bytes());
    }
    bytes.extend_from_slice(data);
    Message::Binary(bytes.into())
}

async fn emit(ws: &mut Socket, opcode: u8, payload: serde_json::Value) -> Result<(), String> {
    ws.send(frame(
        opcode,
        &[],
        &serde_json::to_vec(&payload).map_err(display)?,
    ))
    .await
    .map_err(display)
}

async fn send_rect(ws: &mut Socket, value: DecodedRect) -> Result<(), String> {
    let Rect {
        x,
        y,
        width,
        height,
    } = value.rect;
    match value.payload {
        RectPayload::Rgba(rgba) => {
            if value.rect.is_empty() {
                return Ok(());
            }
            let stride = usize::from(width) * 4;
            if rgba.len() != stride * usize::from(height) {
                return Err("VNC rectangle has an incorrect pixel count".into());
            }
            let rows_per_message = (2 * 1024 * 1024 / stride).max(1);
            for (index, pixels) in rgba.chunks(rows_per_message * stride).enumerate() {
                let row = (index * rows_per_message) as u16;
                let height = (pixels.len() / stride) as u16;
                ws.send(frame(0x02, &[x, y + row, width, height], pixels))
                    .await
                    .map_err(display)?;
            }
            Ok(())
        }
        RectPayload::Jpeg(bytes) => ws
            .send(frame(0x04, &[x, y, width, height], &bytes))
            .await
            .map_err(display),
        RectPayload::CopyRect { src_x, src_y } => ws
            .send(frame(0x03, &[x, y, width, height, src_x, src_y], &[]))
            .await
            .map_err(display),
        RectPayload::H264 { .. } => Err("Unnegotiated VNC H.264 update".into()),
    }
}

pub(super) async fn run(ws: &mut Socket, session: &Session) -> Result<(), String> {
    let result = run_session(ws, session).await;
    if let Err(error) = &result {
        let _ = timeout(
            Duration::from_secs(1),
            emit(
                ws,
                0x0a,
                json!({
                    "code": "RFB_ERROR", "message": error,
                }),
            ),
        )
        .await;
    }
    result
}

async fn run_session(ws: &mut Socket, session: &Session) -> Result<(), String> {
    let config = &session.config;
    let limit = config.handshake_timeout();
    session.status("dialing", None);
    let began = Instant::now();
    let dialed = timeout(
        limit,
        config.route.dial(
            &session.window,
            &session.output,
            &session.id,
            &config.hostname,
            config.port(),
        ),
    )
    .await
    .map_err(|_| "VNC connection timed out")??;
    let dial_time = began.elapsed();
    let (stream, _lease) = dialed.into_stream_and_keepalive();
    session.status("negotiating", None);
    let connecting = timeout(limit + CERT_TIMEOUT, auth::connect(stream, session));
    tokio::pin!(connecting);
    let connected = loop {
        tokio::select! {
            result = &mut connecting => break result.map_err(|_| "VNC handshake timed out")??,
            incoming = ws.next() => match incoming {
                Some(Ok(Message::Ping(_))) => ws.flush().await.map_err(display)?,
                Some(Ok(Message::Close(_)) | Err(_)) | None => return Ok(()),
                _ => {}
            }
        }
    };
    let auth::Connected {
        stream,
        info,
        security,
        security_name,
    } = connected;
    let width = info.width;
    let height = info.height;
    let counts = Arc::new(Counts::default());
    let (read, mut write) = tokio::io::split(Meter(stream, counts.clone()));
    let state = Client::new(
        width,
        height,
        config.read_only.or(config.view_only).unwrap_or(false),
    );
    send(&mut write, &rfb::set_pixel_format(&PIXEL)).await?;
    send(
        &mut write,
        &rfb::set_encodings(&encodings(config.quality.as_deref(), config)),
    )
    .await?;
    emit(
        ws,
        0x01,
        json!({
            "width": width, "height": height, "name": info.name, "securityType": security,
            "securityName": security_name, "supports": state.capabilities, "viewportUpdates": true,
        }),
    )
    .await?;
    session.status("relaying", None);
    send(
        &mut write,
        &rfb::framebuffer_update_request(false, state.area),
    )
    .await?;
    let (events, receive) = mpsc::channel(4);
    let read_frames = async {
        let result = wire::read(read, PIXEL, width, height, &events).await;
        let _ = events.send(Event::End(result)).await;
        std::future::pending::<()>().await;
    };
    let (samples, measurements) = mpsc::channel(1);
    let telemetry = Telemetry::new(counts, dial_time, measurements);
    tokio::select! {
        result = state.relay(ws, write, receive, session, telemetry) => result,
        () = read_frames => Ok(()),
        () = rdp::measure_direct_rtt(session, samples, Duration::from_secs(15)) => Ok(()),
    }
}

async fn send(writer: &mut (impl AsyncWrite + Unpin), packet: &[u8]) -> Result<(), String> {
    writer.write_all(packet).await.map_err(display)?;
    writer.flush().await.map_err(display)
}

async fn send_clipboard(
    writer: &mut (impl AsyncWrite + Unpin),
    body: Vec<u8>,
) -> Result<(), String> {
    let mut packet = Vec::with_capacity(body.len() + 1);
    packet.push(6);
    packet.extend(body);
    send(writer, &packet).await
}

struct Client {
    area: Rect,
    // RFB coordinates stay absolute. Only the subscription changes.
    interest: Rect,
    layout: layout::Layout,
    capabilities: Capabilities,
    read_only: bool,
    paused: bool,
    continuous: bool,
    power: u8,
    clipboard: ClipboardState,
    outgoing_text: Option<String>,
    clipboard_limit: usize,
    peer_flags: u32,
    server_clipboard: bool,
    suppress_clipboard_clear: bool,
}

impl Client {
    fn new(width: u16, height: u16, read_only: bool) -> Self {
        Self {
            area: Rect::new(0, 0, width, height),
            interest: Rect::new(0, 0, width, height),
            layout: layout::Layout::default(),
            capabilities: Capabilities::default(),
            read_only,
            paused: false,
            continuous: false,
            power: 0,
            clipboard: ClipboardState::default(),
            outgoing_text: None,
            clipboard_limit: 0,
            peer_flags: 0,
            server_clipboard: false,
            suppress_clipboard_clear: false,
        }
    }

    async fn relay(
        mut self,
        ws: &mut Socket,
        mut writer: impl AsyncWrite + Unpin,
        mut events: mpsc::Receiver<Event>,
        session: &Session,
        mut stats: Telemetry,
    ) -> Result<(), String> {
        let mut timer = interval(Duration::from_millis(1500));
        timer.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                incoming = ws.next() => {
                    let input = match incoming {
                        Some(Ok(Message::Binary(packet))) => Input::binary(&packet),
                        Some(Ok(Message::Text(packet))) => serde_json::from_str(&packet).ok(),
                        Some(Ok(Message::Ping(_))) => {
                            ws.flush().await.map_err(display)?;
                            continue;
                        }
                        Some(Ok(Message::Pong(_) | Message::Frame(_))) => continue,
                        _ => return Ok(()),
                    };
                    if let Some(input) = input {
                        self.input(input, &mut writer, &session.config).await?;
                    }
                }
                event = events.recv() => {
                    let before = self.capabilities;
                    match event {
                        Some(Event::Rect(value)) => {
                            let r = value.rect;
                            let v = self.interest;
                            if r.x >= v.x + v.width || r.y >= v.y + v.height
                                || r.x.saturating_add(r.width) <= v.x || r.y.saturating_add(r.height) <= v.y {
                                continue;
                            }
                            // CopyRect may refer to pixels that were never sent while cropped.
                            if let RectPayload::CopyRect { src_x, src_y } = &value.payload
                                && (*src_x < v.x || *src_y < v.y
                                    || src_x.saturating_add(r.width) > v.x + v.width
                                    || src_y.saturating_add(r.height) > v.y + v.height)
                            {
                                send(&mut writer, &rfb::framebuffer_update_request(false, v)).await?;
                                continue;
                            }
                            send_rect(ws, value).await?;
                        }
                        Some(Event::Pseudo(value)) => self.pseudo(value, ws, &mut writer).await?,
                        Some(Event::Frame) => {
                            ws.send(frame(0x0b, &[], &[])).await.map_err(display)?;
                            if self.capabilities.continuous_updates && !self.continuous && !self.paused {
                                self.enable_continuous(&mut writer).await?;
                            }
                            if !self.paused && !self.continuous {
                                send(&mut writer, &rfb::framebuffer_update_request(true, self.interest)).await?;
                            }
                        }
                        Some(Event::Clipboard(value)) => self.clipboard(value, ws, &mut writer).await?,
                        Some(Event::Bell) => ws.send(frame(0x08, &[], &[])).await.map_err(display)?,
                        Some(Event::Fence(flags, payload)) => {
                            self.capabilities.fence = true;
                            if flags & fence_flags::REQUEST != 0 {
                                let flags = flags & (fence_flags::BLOCK_BEFORE | fence_flags::BLOCK_AFTER);
                                send(&mut writer, &rfb::client_fence(flags, &payload)).await?;
                            } else {
                                stats.fence_reply(&payload);
                            }
                        }
                        Some(Event::EndContinuous) => {
                            self.capabilities.continuous_updates = true;
                            let was_continuous = std::mem::take(&mut self.continuous);
                            if !self.paused {
                                if was_continuous {
                                    send(&mut writer, &rfb::framebuffer_update_request(true, self.interest)).await?;
                                } else {
                                    self.enable_continuous(&mut writer).await?;
                                }
                            }
                        }
                        Some(Event::Power { version, code: 1 }) => {
                            self.power = version;
                            self.capabilities.xvp = version > 0;
                        }
                        Some(Event::Power { .. }) => {}
                        Some(Event::End(result)) => return result,
                        None => return Ok(()),
                    }
                    if self.capabilities != before {
                        emit(ws, 0x0c, json!({ "supports": self.capabilities })).await?;
                    }
                }
                _ = timer.tick() => {
                    stats.emit(session);
                    if self.capabilities.fence {
                        stats.send_probe(&mut writer).await?;
                    }
                }
            }
        }
    }

    async fn enable_continuous(
        &mut self,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), String> {
        send(writer, &rfb::enable_continuous_updates(true, self.interest)).await?;
        self.continuous = true;
        Ok(())
    }

    async fn resize(
        &mut self,
        width: u16,
        height: u16,
        screens: Option<Vec<Screen>>,
        ws: &mut Socket,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), String> {
        let changed = (width, height) != (self.area.width, self.area.height);
        if changed {
            self.area = Rect::new(0, 0, width, height);
            self.interest = self.area;
            ws.send(frame(0x06, &[width, height], &[]))
                .await
                .map_err(display)?;
        }
        if self.layout.update(self.area, changed, screens) {
            self.publish_layout(ws).await?;
        }
        if changed && self.continuous {
            self.enable_continuous(writer).await?;
        }
        Ok(())
    }

    async fn publish_layout(&mut self, ws: &mut Socket) -> Result<(), String> {
        // The renderer only knows how to send single-output SetDesktopSize.
        // Never let dynamic mode replace the server's multi-monitor geometry.
        self.capabilities.extended_desktop_size = self.layout.resize_target().is_some();
        emit(ws, SCREEN_LAYOUT, self.layout.payload(self.area)).await
    }

    async fn pseudo(
        &mut self,
        value: PseudoRect,
        ws: &mut Socket,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), String> {
        match value {
            PseudoRect::DesktopSize { width, height } => {
                self.resize(width, height, None, ws, writer).await?;
                if !self.paused {
                    send(
                        writer,
                        &rfb::framebuffer_update_request(false, self.interest),
                    )
                    .await?;
                }
            }
            PseudoRect::ExtendedDesktopSize {
                reason,
                status,
                width,
                height,
                screens,
            } => {
                // Use the same acceptance rules as the wire decoder. A failed
                // SetDesktopSize reply describes the rejected configuration.
                if matches!((reason, status), (0 | 2, _) | (1, 0)) {
                    self.resize(width, height, Some(screens), ws, writer)
                        .await?;
                }
            }
            PseudoRect::AppleLayout(layout) => {
                if self.layout.apple(self.area, &layout) {
                    self.publish_layout(ws).await?;
                }
            }
            PseudoRect::DesktopName(name) => ws
                .send(frame(0x09, &[], name.as_bytes()))
                .await
                .map_err(display)?,
            PseudoRect::Cursor(cursor) => {
                ws.send(frame(
                    0x05,
                    &[
                        cursor.hotspot_x,
                        cursor.hotspot_y,
                        cursor.width,
                        cursor.height,
                    ],
                    &cursor.pixels,
                ))
                .await
                .map_err(display)?;
            }
            PseudoRect::FenceCapable => self.capabilities.fence = true,
            PseudoRect::QemuExtKeyCapable => self.capabilities.qemu_extended_key_event = true,
            PseudoRect::ContinuousUpdatesCapable if !self.capabilities.continuous_updates => {
                self.capabilities.continuous_updates = true;
            }
            _ => {}
        }
        Ok(())
    }

    async fn input(
        &mut self,
        input: Input,
        writer: &mut (impl AsyncWrite + Unpin),
        config: &Config,
    ) -> Result<(), String> {
        match input {
            Input::Viewport {
                x,
                y,
                width,
                height,
            } => {
                let rect = Rect::new(x, y, width, height);
                if rect.is_empty()
                    || x.checked_add(width).is_none_or(|n| n > self.area.width)
                    || y.checked_add(height).is_none_or(|n| n > self.area.height)
                {
                    return Ok(());
                }
                self.interest = rect;
                if self.continuous {
                    self.enable_continuous(writer).await?;
                }
                send(writer, &rfb::framebuffer_update_request(false, rect)).await?;
            }
            Input::Refresh { incremental } if !incremental || !self.continuous => {
                send(
                    writer,
                    &rfb::framebuffer_update_request(incremental, self.interest),
                )
                .await?
            }
            Input::Pause { paused } if paused != self.paused => {
                self.paused = paused;
                if !paused && !self.continuous {
                    send(
                        writer,
                        &rfb::framebuffer_update_request(true, self.interest),
                    )
                    .await?;
                }
            }
            Input::SetEncodings { quality } if !quality.is_empty() => {
                send(
                    writer,
                    &rfb::set_encodings(&encodings(Some(&quality), config)),
                )
                .await?;
                send(
                    writer,
                    &rfb::framebuffer_update_request(false, self.interest),
                )
                .await?;
            }
            Input::SetReadOnly { read_only } => self.read_only = read_only,
            _ if self.read_only => {}
            Input::Pointer { x, y, buttons } => {
                send(writer, &rfb::pointer_event(x, y, buttons)).await?
            }
            Input::Key { keysym, down } => send(writer, &rfb::key_event(keysym, down)).await?,
            Input::QemuKey {
                keysym,
                keycode,
                down,
            } => {
                if self.capabilities.qemu_extended_key_event {
                    send(writer, &rfb::qemu_extended_key_event(keysym, keycode, down)).await?;
                } else {
                    send(writer, &rfb::key_event(keysym, down)).await?;
                }
            }
            Input::Resize { width, height } => {
                let Some(target) = self.layout.resize_target() else {
                    return Ok(());
                };
                let width = width.clamp(1, 8192);
                let height = height.clamp(1, 8192);
                let screen = Screen {
                    width,
                    height,
                    ..target
                };
                send(writer, &rfb::set_desktop_size(width, height, &[screen])).await?;
            }
            Input::Clipboard { text } if text.len() <= clipboard::MAX_INBOUND_TEXT => {
                self.set_clipboard(text, writer).await?;
            }
            Input::Xvp { action } if self.power > 0 => {
                let code = match action.as_str() {
                    "shutdown" => 2,
                    "reboot" => 3,
                    "reset" => 4,
                    _ => return Ok(()),
                };
                send(writer, &[250, 0, self.power.min(1), code]).await?;
            }
            _ => {}
        }
        Ok(())
    }

    async fn set_clipboard(
        &mut self,
        text: String,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), String> {
        let flags = self.peer_flags;
        let body = if flags & clipboard::ACTION_PROVIDE != 0 && text.len() < self.clipboard_limit {
            clipboard::encode_provide_text(&text)
        } else if flags & (clipboard::FORMAT_TEXT | clipboard::ACTION_NOTIFY)
            == clipboard::FORMAT_TEXT | clipboard::ACTION_NOTIFY
        {
            clipboard::encode_notify(&self.clipboard, clipboard::FORMAT_TEXT)
        } else {
            clipboard::encode_legacy_text(&self.clipboard, &text)
        };
        self.outgoing_text = Some(text);
        self.suppress_clipboard_clear = self.server_clipboard;
        self.server_clipboard = false;
        send_clipboard(writer, body).await
    }

    async fn clipboard(
        &mut self,
        payload: CutTextPayload,
        ws: &mut Socket,
        writer: &mut (impl AsyncWrite + Unpin),
    ) -> Result<(), String> {
        let (flags, data, length) = match payload {
            CutTextPayload::Legacy(data) => (0, data, 1),
            CutTextPayload::Extended(data) => (
                u32::from_be_bytes(data[..4].try_into().map_err(display)?),
                data,
                -1,
            ),
        };
        if flags & clipboard::ACTION_CAPS != 0 {
            self.capabilities.extended_clipboard = true;
            self.peer_flags = flags;
            self.clipboard_limit = data
                .get(4..8)
                .and_then(|window| window.try_into().ok())
                .map_or(0, |bytes| u32::from_be_bytes(bytes) as usize);
            self.capabilities.unicode_clipboard = flags
                & (clipboard::FORMAT_TEXT | clipboard::ACTION_NOTIFY)
                == clipboard::FORMAT_TEXT | clipboard::ACTION_NOTIFY;
            send_clipboard(writer, clipboard::encode_caps()).await?;
        } else if flags & clipboard::ACTION_REQUEST != 0 {
            if let Some(text) = self
                .outgoing_text
                .as_ref()
                .filter(|_| flags & clipboard::FORMAT_TEXT != 0)
            {
                send_clipboard(writer, clipboard::encode_provide_text(text)).await?;
            }
        } else if flags & clipboard::ACTION_PEEK != 0 {
            let available = if self.outgoing_text.is_some() {
                clipboard::FORMAT_TEXT
            } else {
                0
            };
            send_clipboard(writer, clipboard::encode_notify(&self.clipboard, available)).await?;
        } else if flags & clipboard::ACTION_NOTIFY != 0 {
            if flags & clipboard::FORMAT_TEXT != 0 {
                self.outgoing_text = None;
                self.server_clipboard = true;
                send_clipboard(writer, clipboard::encode_request(clipboard::FORMAT_TEXT)).await?;
            } else {
                self.server_clipboard = false;
                if !std::mem::take(&mut self.suppress_clipboard_clear) {
                    ws.send(frame(0x07, &[], &[])).await.map_err(display)?;
                }
            }
        } else {
            self.outgoing_text = None;
            self.server_clipboard = true;
            let mut packet = vec![0; 3];
            packet.extend_from_slice(&(length * data.len() as i32).to_be_bytes());
            packet.extend(data);
            if let Some(text) = clipboard::handle_server_cut_text(&mut self.clipboard, &packet) {
                ws.send(frame(0x07, &[], text.as_bytes()))
                    .await
                    .map_err(display)?;
            }
        }
        Ok(())
    }
}

struct Telemetry {
    counts: Arc<Counts>,
    samples: mpsc::Receiver<f64>,
    measured_at: Instant,
    rx: rdp::Traffic,
    tx: rdp::Traffic,
    rtt: f64,
    sequence: u32,
    pending: Option<(Instant, [u8; 8])>,
}

impl Telemetry {
    fn new(counts: Arc<Counts>, dial_time: Duration, samples: mpsc::Receiver<f64>) -> Self {
        Self {
            counts,
            samples,
            measured_at: Instant::now(),
            rx: rdp::Traffic::default(),
            tx: rdp::Traffic::default(),
            rtt: dial_time.as_secs_f64() * 1000.0,
            sequence: 0,
            pending: None,
        }
    }

    fn smooth(&mut self, sample: f64) {
        self.rtt = self.rtt * 0.6 + sample * 0.4;
    }

    fn fence_reply(&mut self, payload: &[u8]) {
        if let Some((sent, _)) = self.pending.filter(|(_, probe)| *probe == payload) {
            self.pending = None;
            self.smooth(sent.elapsed().as_secs_f64() * 1000.0);
        }
    }

    async fn send_probe(&mut self, writer: &mut (impl AsyncWrite + Unpin)) -> Result<(), String> {
        if self
            .pending
            .is_some_and(|(sent, _)| sent.elapsed() < Duration::from_secs(3))
        {
            return Ok(());
        }
        self.sequence = self.sequence.wrapping_add(1);
        let mut payload = *b"NCFT\0\0\0\0";
        payload[4..].copy_from_slice(&self.sequence.to_be_bytes());
        self.pending = Some((Instant::now(), payload));
        send(writer, &rfb::client_fence(fence_flags::REQUEST, &payload)).await
    }

    fn emit(&mut self, session: &Session) {
        if let Ok(sample) = self.samples.try_recv() {
            self.smooth(sample);
        }
        let elapsed = self.measured_at.elapsed().as_secs_f64().max(0.05);
        self.measured_at = Instant::now();
        let (rx, tx) = self.counts.totals();
        self.rx.add(rx.saturating_sub(self.rx.total) as usize);
        self.tx.add(tx.saturating_sub(self.tx.total) as usize);
        self.rx.sample(elapsed, 0.35);
        self.tx.sample(elapsed, 0.35);
        session.emit(
            "netcatty:remote-desktop:stats",
            json!({
                "protocol": "vnc", "rttMs": self.rtt.round() as u64,
                "rxBps": self.rx.rate.round() as u64, "txBps": self.tx.rate.round() as u64,
                "totalRxBytes": rx, "totalTxBytes": tx, "ts": chrono::Utc::now().timestamp_millis(),
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn resize_only_sends_a_confirmed_single_output_and_keeps_its_id_and_flags() {
        let config =
            serde_json::from_value(json!({"protocol": "vnc", "hostname": "localhost"})).unwrap();
        let mut client = Client::new(7680, 2160, false);
        let mut wire = Vec::new();
        let request = || Input::Resize {
            width: 1920,
            height: 1080,
        };
        let left = Screen {
            id: 18,
            flags: 9,
            x: 0,
            y: 0,
            width: 3840,
            height: 2160,
            primary: false,
        };
        client.layout.update(
            client.area,
            false,
            Some(vec![
                left,
                Screen {
                    id: 20,
                    x: 3840,
                    ..left
                },
            ]),
        );
        client.input(request(), &mut wire, &config).await.unwrap();
        assert!(wire.is_empty());
        client.layout.update(
            client.area,
            false,
            Some(vec![Screen {
                width: 7680,
                ..left
            }]),
        );
        client.input(request(), &mut wire, &config).await.unwrap();
        assert_eq!(
            wire,
            rfb::set_desktop_size(
                1920,
                1080,
                &[Screen {
                    width: 1920,
                    height: 1080,
                    ..left
                }]
            )
        );
    }

    #[tokio::test]
    async fn crop_uses_absolute_rfb_coordinates_and_independent_full_refresh() {
        let config =
            serde_json::from_value(json!({"protocol":"vnc","hostname":"localhost"})).unwrap();
        let mut client = Client::new(7680, 2160, false);
        let mut wire = Vec::new();
        let crop = Rect::new(3840, 0, 3840, 2160);
        let packet = [0x1a, 15, 0, 0, 0, 15, 0, 8, 112];
        client
            .input(Input::binary(&packet).unwrap(), &mut wire, &config)
            .await
            .unwrap();
        assert_eq!(wire, rfb::framebuffer_update_request(false, crop));
        wire.clear();
        client
            .input(
                Input::Viewport {
                    x: 65535,
                    y: 0,
                    width: 42,
                    height: 42,
                },
                &mut wire,
                &config,
            )
            .await
            .unwrap();
        client
            .input(Input::Refresh { incremental: true }, &mut wire, &config)
            .await
            .unwrap();
        assert_eq!(wire, rfb::framebuffer_update_request(true, crop));
        assert_eq!(client.area.width, 7680);
        wire.clear();
        client.enable_continuous(&mut wire).await.unwrap();
        assert_eq!(wire, rfb::enable_continuous_updates(true, crop));
    }

    #[tokio::test]
    async fn continuous_updates_skip_incremental_refresh_but_allow_a_full_refresh() {
        let config =
            serde_json::from_value(json!({"protocol": "vnc", "hostname": "localhost"})).unwrap();
        let mut client = Client::new(640, 480, false);
        let mut wire = Vec::new();
        client.enable_continuous(&mut wire).await.unwrap();
        assert_eq!(wire, rfb::enable_continuous_updates(true, client.area));
        wire.clear();
        for input in [
            Input::Refresh { incremental: true },
            Input::Pause { paused: true },
            Input::Pause { paused: false },
        ] {
            client.input(input, &mut wire, &config).await.unwrap();
        }
        assert!(wire.is_empty());
        client
            .input(Input::Refresh { incremental: false }, &mut wire, &config)
            .await
            .unwrap();
        assert_eq!(wire, rfb::framebuffer_update_request(false, client.area));
        wire.clear();
        client.continuous = false;
        client
            .input(Input::Refresh { incremental: true }, &mut wire, &config)
            .await
            .unwrap();
        assert_eq!(wire, rfb::framebuffer_update_request(true, client.area));
    }
}
