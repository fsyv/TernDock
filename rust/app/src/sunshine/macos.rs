//! macOS hosts Moonlight in process. Its global transport state is protected by
//! an exclusive lease. No native input event or capture targets the local desktop.
mod capture;
mod controls;
pub(super) mod microphone;
#[path = "../../../sunshine-player/src/desktop_input.rs"]
mod input;
pub(super) mod metrics;

use super::{AppLock, Session, error, hosts};
use deskferry_stream::{
    AgentClipboard, AgentClipboardKind, AudioConfig, Clipboard, ClipboardKind, Config, Connection,
    Frame, Sink, Status, VIDEO_AV1, VIDEO_H264, VIDEO_HEVC, VideoConfig, macos::Media,
};
use deskferry_sunshine::{DisplayTarget, LaunchOptions};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tauri::Manager;

use super::View;
use uuid::Uuid;

static PLAYER: Mutex<()> = Mutex::new(());

fn eligible(view: &View, owner: &str, connection: Uuid) -> bool {
    view.owner == owner
        && view.connection_id == connection
        && view.ready
        && !view.stopped
        && view.input["config"]["viewOnly"] == false
        && view
            .layout
            .as_ref()
            .is_some_and(|(_, layout)| layout.visible && layout.focused)
}

fn foreground(session: &Session, owner: &str, connection: Uuid) -> bool {
    // No View lock while Tauri marshals the focus query onto AppKit.
    session
        .app
        .get_webview_window(owner)
        .is_some_and(|window| window.is_focused().unwrap_or(false))
        && session.current()
        && eligible(&session.view.lock().unwrap(), owner, connection)
}

pub(super) fn request_paste(session: &Session, owner: &str) -> Result<(), String> {
    let id = session.view.lock().unwrap().connection_id;
    if !foreground(session, owner, id) {
        return Err("请在当前可控制的串流窗口中键入剪贴板。".into());
    }
    let revision = crate::native_bridge::mac_clipboard::text_revision(
        netcatty_macos_login::pasteboard::content(),
    )?;
    session.send(json!({"type":"paste","owner":owner,"connection":id,"clipboardRevision":revision}))
}

// ServerCodecModeSupport and Moonlight's decoder bitmask use different AV1 bits.
// Offer only 8-bit 4:2:0. Keep H.264 in every offer, as on Windows.
fn formats(codec: &str, modes: u32, hevc: bool, av1: bool) -> i32 {
    VIDEO_H264 | match codec {
        "av1" if av1 && modes & 0x0001_0000 != 0 => VIDEO_AV1,
        "auto" | "hevc" if hevc && modes & 0x0100 != 0 => VIDEO_HEVC,
        _ => 0,
    }
}

#[derive(Default, Clone, Copy)]
struct Video {
    format: i32,
    failed_keys: u8,
    size: (u32, u32),
    hardware: bool,
    frames: metrics::Frames,
}

impl Video {
    fn label(&self) -> &'static str {
        match self.format {
            VIDEO_AV1 => "AV1",
            VIDEO_HEVC => "HEVC",
            _ => "H.264",
        }
    }

    fn needs_compatibility(&self) -> bool {
        matches!(self.format, VIDEO_AV1 | VIDEO_HEVC) && self.failed_keys >= 2
    }

    fn record(&mut self, result: Option<(u32, u32, bool)>, elapsed: Duration) -> bool {
        self.frames.received += 1;
        let Some((w, h, hardware)) = result else {
            return false;
        };
        self.frames.decoded += 1;
        self.frames.decode += elapsed;
        self.size = (w, h);
        self.hardware = hardware;
        true
    }
}

struct Output {
    surface: Arc<Media>,
    video: Mutex<Video>,
    offered: i32,
    hardware: bool,
    verified: AtomicBool,
    ended: AtomicBool,
    volume: AtomicU8,
    clipboard: Mutex<Option<String>>,
    motors: Mutex<controls::Motors>,
}

impl Output {
    fn receive_text(&self, bytes: &[u8]) {
        if self.verified.load(Ordering::Acquire)
            && !bytes.is_empty()
            && bytes.len() <= 60_000
            && let Ok(text) = std::str::from_utf8(bytes)
            && !text.contains('\0')
        {
            *self.clipboard.lock().unwrap() = Some(text.into());
        }
    }
}

impl Sink for Output {
    fn video_setup(&self, config: VideoConfig) -> bool {
        if !matches!(config.format, VIDEO_H264 | VIDEO_HEVC | VIDEO_AV1)
            || config.format & self.offered == 0
            || !(1..=8192).contains(&config.width)
            || !(1..=8192).contains(&config.height)
        {
            return false;
        }
        self.video.lock().unwrap().format = config.format;
        true
    }

    fn video(&self, frame: Frame<'_>) -> bool {
        let start = Instant::now();
        let format = self.video.lock().unwrap().format;
        let result = match format {
            VIDEO_HEVC => self.surface.decode_annex_b(frame.data, self.hardware, true),
            VIDEO_AV1 => self.surface.decode_av1(frame.data, frame.keyframe),
            VIDEO_H264 => self.surface.decode(frame.data, self.hardware),
            _ => return false,
        };
        let mut video = self.video.lock().unwrap();
        if result.is_some() {
            video.failed_keys = 0;
        } else if frame.keyframe {
            video.failed_keys = video.failed_keys.saturating_add(1);
        }
        video.record(result, start.elapsed())
    }

    fn status(&self, status: Status) {
        if matches!(status, Status::Terminated(_)) {
            self.ended.store(true, Ordering::Release);
        }
    }

    fn audio_setup(&self, config: AudioConfig) -> bool {
        if config.sample_rate == 48000
            && config.channels == 2
            && config.streams == 1
            && config.coupled_streams == 1
        {
            self.surface.setup_audio(config.samples_per_frame);
        }
        // Keep the video session usable when the audio device is unavailable.
        true
    }

    fn audio(&self, packet: &[u8]) {
        if self.verified.load(Ordering::Acquire) && !packet.is_empty() {
            self.surface
                .audio(packet, self.volume.load(Ordering::Relaxed));
        }
    }

    fn clipboard(&self, item: Clipboard<'_>) {
        if item.kind == ClipboardKind::Text {
            self.receive_text(item.data);
        }
    }

    fn rumble(&self, effect: deskferry_stream::Rumble) {
        // Never block the transport on a WebView callback.
        if self.verified.load(Ordering::Acquire) && !self.ended.load(Ordering::Acquire) {
            self.motors.lock().unwrap().receive(effect);
        }
    }

    fn clipboard_raw(&self, packet: &[u8]) {
        if let Ok(item) = AgentClipboard::decode(packet)
            && item.kind == AgentClipboardKind::Text
        {
            self.receive_text(item.bytes);
        }
    }
}

fn number(config: &Value, key: &str, range: std::ops::RangeInclusive<u32>) -> Result<u32, String> {
    config[key]
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .filter(|n| range.contains(n))
        .ok_or_else(|| format!("无效的串流参数 {key}"))
}

fn volume(config: &Value) -> u8 {
    if config["audio"] == true {
        config["volume"].as_u64().unwrap_or(100).min(100) as u8
    } else {
        0
    }
}

fn validate(config: &Value) -> Result<(), String> {
    for (field, range) in [
        ("width", 320..=8192),
        ("height", 200..=8192),
        ("fps", 1..=480),
        ("bitrate", 1..=1000),
    ] {
        number(config, field, range)?;
    }
    if !matches!(config["codec"].as_str(), Some("auto" | "h264" | "hevc" | "av1"))
        || config["hdr"] == true
        || config["chroma444"] == true
    {
        return Err(
            "请选择受支持的视频编码和 SDR 4:2:0。".into(),
        );
    }
    // A saved Windows microphone preference never grants local capture.
    Ok(())
}

fn needs_reopen(old: &Value, new: &Value) -> bool {
    [
        "width",
        "height",
        "resolution",
        "fps",
        "followRefresh",
        "displayId",
        "hostAudio",
        "audio",
        "hardware",
        "codec",
        "bitrate",
        "autoBitrate",
        "quality",
    ]
    .iter()
    .any(|key| old[*key] != new[*key])
}

#[derive(PartialEq)]
enum Next {
    Closed,
    Restart,
    Microphone(bool),
    Compatibility,
    Interrupted,
    // The live player already revoked input and notified the UI before
    // dropping the transport, which can block during a desktop switch.
    LostVideo,
}

#[derive(Default)]
struct FrameWait {
    requested: bool,
}

impl FrameWait {
    // Ask once per gap, including when the first IDR was lost. A static
    // desktop must not create a stream of keyframe requests.
    fn request_due(&mut self, gap: Duration) -> bool {
        if gap < Duration::from_secs(2) || self.requested {
            return false;
        }
        self.requested = true;
        true
    }
}

// A launch GET has side effects. A malformed or lost response is not
// evidence that the app failed to start, and must not trigger another launch.
fn launch_failure(reason: &deskferry_sunshine::Error) -> Value {
    use deskferry_sunshine::Error;
    let code = match reason {
        Error::DisplayDeferred { .. } => "DISPLAY_CONFIG_DEFERRED",
        Error::NoActiveDisplay { .. } => "NO_ACTIVE_DISPLAY",
        Error::VirtualTopology { .. } => "DISPLAY_UNAVAILABLE",
        Error::NoAppToResume => "NO_APP_TO_RESUME",
        Error::Network { source, .. } if source.is_connect() => "START_FAILED",
        Error::Timeout(_) | Error::Network { .. } | Error::Response(_) => {
            return json!({
                "type":"error", "startCode":"START_UNCONFIRMED",
                "message":"无法确认串流是否已启动。已停止自动重试，请检查主机上的 Sunshine 会话后重新连接。"
            });
        }
        _ => "START_FAILED",
    };
    json!({"type":"error","startCode":code,"message":reason.to_string()})
}

impl super::View {
    fn has_played_app(&self) -> bool {
        // connection_id is minted on ready and survives reconnecting.
        !self.stopped && self.input["appId"].is_u64() && !self.connection_id.is_nil()
    }
}

impl Session {
    // AppKit must not lock the session. Use the same generation-bound input
    // path as a WebView gesture on both Sunshine and native plugin streams.
    pub(super) fn window_keys(self: &Arc<Self>, generation: u64, capture: Option<u64>) -> deskferry_stream::macos::WindowKeys {
        use deskferry_stream::macos::WindowInput;
        let session = Arc::downgrade(self);
        Box::new(move |input| {
            let Some(session) = session.upgrade() else { return false };
            let release = matches!(input, WindowInput::Blur | WindowInput::Release | WindowInput::Escape { down: false, .. });
            let event = match input {
                WindowInput::CommandTap => json!({"type":"commandTap"}),
                WindowInput::Capture(locked) => json!({"type":"captureResult","id":capture,"locked":locked}),
                WindowInput::Motion(x, y) => json!({"type":"relative","delta":[x,y]}),
                WindowInput::Blur => json!({"type":"blur"}),
                WindowInput::Release => json!({"type":"releaseCapture"}),
                WindowInput::Escape { down, modifiers } => {
                    json!({"type":"key","vk":27,"down":down,"modifiers":modifiers})
                }
                WindowInput::EditChord { vk, shift } => json!({"type":"editChord","vk":vk,"shift":shift}),
            };
            let packet = json!({"type":"manualInput","desktopGeneration":generation,"event":event});
            if session.send(packet).is_ok() {
                return true;
            }
            if release {
                // A saturated adapter queue must never leave pressed keys behind.
                session.adapter_stop.cancel();
            }
            false
        })
    }

    fn renderer_visible(&self) -> bool {
        let owner = {
            let view = self.view.lock().unwrap();
            if view.stopped
                || !view
                    .layout
                    .as_ref()
                    .is_some_and(|(_, layout)| layout.visible)
            {
                return false;
            }
            view.owner.clone()
        };
        // A selected pane can still be minimized. Never hold the session
        // mutex while asking AppKit about the native window.
        self.app.get_webview_window(&owner).is_some_and(|window| {
            window.is_visible().unwrap_or(false) && !window.is_minimized().unwrap_or(true)
        })
    }

    fn current(&self) -> bool {
        !self.view.lock().unwrap().stopped && self.app.state::<AppLock>().require_unlocked().is_ok()
    }

    fn notify_player(self: &Arc<Self>, event: Value) {
        self.handle_output(event, 0);
    }

    pub(super) fn supervise(
        self: &Arc<Self>,
        rx: mpsc::Receiver<Value>,
        peers: Vec<Value>,
    ) -> Result<(), String> {
        let _exclusive = PLAYER
            .try_lock()
            .map_err(|_| "macOS 一次只能打开一路 Sunshine 串流，请先关闭原串流。")?;
        let mut generation = 0_u64;
        let mut retries = 0;
        let mut identity = None;
        let mut recovery = capture::Recovery::default();
        let mut compatibility = false;
        let mut mic_channel = None;
        while self.current() {
            generation += 1;
            let input = self.view.lock().unwrap().input.clone();
            validate(&input["config"])?;
            let prepared = match hosts::prepare(&self.app, &input, &peers) {
                Ok(host) => host,
                Err(reason) if retries > 0 && retries < 6 => {
                    self.notify_player(json!({"type":"status","message":reason}));
                    retries += 1;
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
                Err(reason) => return Err(reason),
            };
            let id = (
                prepared.info.id.clone(),
                prepared.info.capture_output_id.clone(),
                prepared.app_id,
            );
            if identity.get_or_insert_with(|| id.clone()) != &id {
                return Err("Sunshine 主机、固定输出或应用入口已改变，请重新打开会话。".into());
            }
            // Never launch a game again just to recover a decoder.
            if (compatibility || mic_channel.is_some()) && prepared.info.current_app != Some(prepared.app_id) {
                return Err("串流已结束，未重新启动应用。请确认主机后重新连接。".into());
            }
            if retries > 0 && input.get("appId").is_some() && prepared.info.current_app.is_none() {
                // Only an authenticated, identity-checked idle host can end an
                // app window. A failed first launch must remain actionable.
                if self.view.lock().unwrap().has_played_app() {
                    self.close_if_current();
                    break;
                }
                return Err("应用已结束，请从远程应用中重新打开。".into());
            }
            let started = Instant::now();
            let result = self.play(
                &rx,
                prepared,
                input["config"].clone(),
                generation,
                &mut recovery,
                compatibility,
                mic_channel.take().unwrap_or(false),
            );
            if let Some(media) = self.view.lock().unwrap().surface.take() {
                media.hide();
            }
            if !self.current() {
                break;
            }
            let next = result?;
            match next {
                Next::Closed => break,
                Next::Microphone(offer) => mic_channel = Some(offer),
                Next::Restart => {
                    retries = 0;
                    compatibility = false;
                }
                Next::Compatibility => {
                    compatibility = true;
                    self.notify_player(json!({"type":"status","message":"解码失败，正在使用 H.264 恢复当前串流…"}));
                }
                Next::Interrupted | Next::LostVideo => {
                    if started.elapsed() >= Duration::from_secs(30) {
                        retries = 0;
                    }
                    if self.view.lock().unwrap().input["config"]["autoReconnect"] != true
                        || retries >= 6
                    {
                        return Err("Sunshine 串流已中断，请检查主机后重连。".into());
                    }
                    retries += 1;
                }
            }
            if next != Next::LostVideo {
                self.notify_player(json!({"type":"reconnecting"}));
            }
            if retries != 0 {
                // Give the previous stream a short settling interval. Keep
                // the full backoff for failed starts and repeated failures.
                let delay = if next == Next::LostVideo && retries == 1 {
                    Duration::from_millis(500)
                } else {
                    Duration::from_secs(3)
                };
                std::thread::sleep(delay);
            }
        }
        Ok(())
    }

    fn play(
        self: &Arc<Self>,
        rx: &mpsc::Receiver<Value>,
        host: hosts::Prepared,
        mut config: Value,
        generation: u64,
        recovery: &mut capture::Recovery,
        compatibility: bool,
        mic_channel: bool,
    ) -> Result<Next, String> {
        let mut options = LaunchOptions {
            app_id: host.app_id,
            width: number(&config, "width", 320..=8192)?,
            height: number(&config, "height", 200..=8192)?,
            fps: number(&config, "fps", 1..=480)?,
            display: DisplayTarget::Default,
            play_audio_on_host: config["hostAudio"] == true,
        };
        if config["resolution"] == "local" || config["followRefresh"] == true {
            let owner = self.view.lock().unwrap().owner.clone();
            let window = self
                .app
                .get_webview_window(&owner)
                .ok_or("串流窗口已关闭。")?;
            let [width, height, fps] =
                deskferry_stream::macos::screen_mode(super::window_id(&window)?)
                    .ok_or("无法确认本机显示器参数，请选择固定分辨率和帧率。")?;
            if config["resolution"] == "local" {
                options.width = width.clamp(320, 8192) & !1;
                options.height = height.clamp(200, 8192) & !1;
            }
            if config["followRefresh"] == true && fps > 0 {
                options.fps = fps.min(480);
            }
        }
        let plan = match capture::prepare(&host, &config, &mut options, recovery) {
            Ok(plan) => plan,
            Err(message) => {
                self.notify_player(
                    json!({"type":"error","startCode":"DISPLAY_UNAVAILABLE","message":message}),
                );
                return Ok(Next::Closed);
            }
        };
        let watch_desktop = host.info.capture_output_id.is_none()
            && self.view.lock().unwrap().input.get("appId").is_none()
            && matches!(
                plan,
                capture::Plan::Default
                    | capture::Plan::Headless(_)
                    | capture::Plan::ResumeHeadless(_)
            );
        let mut black = deskferry_stream::BlackWatch::default();
        let requested_mbps = if config["autoBitrate"] == true {
            let quality = match config["quality"].as_str() {
                Some("smooth") => 0.65,
                Some("high") => 1.5,
                _ => 1.0,
            };
            deskferry_stream::automatic_bitrate_mbps(
                options.width,
                options.height,
                options.fps,
                quality,
                false,
            )
        } else {
            number(&config, "bitrate", 1..=1000)?
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let launch = match host.client.start(&host.info, &options) {
            Ok(launch) => launch,
            Err(deskferry_sunshine::Error::DisplayDeferred {
                recoverable: true, ..
            }) if config["autoReconnect"] == true => return Ok(Next::Interrupted),
            Err(reason) => {
                self.notify_player(launch_failure(&reason));
                return Ok(Next::Closed);
            }
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let hardware = config["hardware"] != false;
        let offered = if compatibility {
            VIDEO_H264
        } else {
            formats(
                config["codec"].as_str().unwrap_or("auto"),
                host.info.codec_modes,
                hardware && deskferry_stream::macos::supports_hevc(),
                hardware && deskferry_stream::macos::supports_av1(),
            )
        };
        let output = Arc::new(Output {
            offered,
            surface: Arc::new(Media::new().ok_or("无法初始化 macOS 播放器。")?),
            video: Mutex::default(),
            hardware,
            verified: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            volume: AtomicU8::new(volume(&config)),
            clipboard: Mutex::default(),
            motors: Mutex::default(),
        });
        let stream = Config {
            host: host.address,
            app_version: host.info.app_version,
            gfe_version: Some(host.info.gfe_version),
            rtsp_url: launch.rtsp_url,
            server_codec_modes: host.info.codec_modes,
            width: options.width,
            height: options.height,
            fps: options.fps,
            bitrate_kbps: requested_mbps * 1000,
            remote_input_key: launch.input_key,
            remote_input_iv: launch.input_iv,
            audio: config["audio"] == true,
        };
        let stream_options = deskferry_stream::StreamOptions {
            video_formats: offered,
            microphone: mic_channel,
            ..Default::default()
        };
        let mut link = match Connection::start_with_options(stream, output.clone(), stream_options) {
            Ok(link) => link,
            Err(_) if mic_channel => {
                self.notify_player(json!({"type":"status","message":"无法建立麦克风通道，正在恢复原串流。"}));
                return Ok(Next::Microphone(false));
            }
            Err(reason) if generation > 1 && config["autoReconnect"] == true => {
                self.notify_player(json!({"type":"status","message":error(reason)}));
                return Ok(Next::Interrupted);
            }
            Err(reason) => return Err(error(reason)),
        };
        if !self.current() {
            return Ok(Next::Closed);
        }
        let returning = match plan.verify(&host.client, || {
            !self.current() || output.ended.load(Ordering::Acquire)
        }) {
            Ok(returning) => returning,
            Err(_)
                if self.current()
                    && matches!(plan, capture::Plan::Headless(_))
                    && config["autoReconnect"] == true
                    && recovery.resume_started(host.app_id) =>
            {
                self.notify_player(json!({"type":"status",
                    "message":"正在重新核对临时虚拟屏和运行中的应用…"}));
                return Ok(Next::Interrupted);
            }
            Err(message) => {
                self.notify_player(
                    json!({"type":"error","startCode":"DISPLAY_UNAVAILABLE","message":message}),
                );
                return Ok(Next::Closed);
            }
        };
        let waiting_since = Instant::now();
        let mut wait = FrameWait::default();
        loop {
            let video = *output.video.lock().unwrap();
            if video.frames.decoded > 0 {
                break;
            }
            if video.needs_compatibility() {
                return Ok(Next::Compatibility);
            }
            if !self.current() {
                return Ok(Next::Closed);
            }
            if output.ended.load(Ordering::Acquire) {
                return Ok(Next::Interrupted);
            }
            if waiting_since.elapsed() > Duration::from_secs(15) {
                // Some hosts send only one IDR on a static screen. A failed
                // keyframe must still get the same bounded recovery as motion.
                if video.failed_keys > 0 && matches!(video.format, VIDEO_HEVC | VIDEO_AV1) {
                    return Ok(Next::Compatibility);
                }
                self.notify_player(json!({"type":"error","startCode":"NO_FIRST_FRAME",
                    "message":format!("VideoToolbox 未收到可解码的 {} 首帧。", video.label())}));
                return Ok(Next::Closed);
            }
            if wait.request_due(waiting_since.elapsed()) {
                let _ = link.request_keyframe();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        recovery.verified(returning);
        // WebKit hides the local pointer only over the controlled picture.
        // This player does not render a separate cursor shape. On resume
        // explicitly undo a previous client's request for cursor-free video.
        if link.host_features().unwrap_or_default() & deskferry_stream::HOST_CURSOR_SHAPE != 0 {
            let _ = link.set_local_cursor(false);
        }
        self.view.lock().unwrap().surface = Some(output.surface.clone());
        output.verified.store(true, Ordering::Release);
        let mut desktop_generation = generation << 32;
        self.notify_player(json!({"type":"ready","desktopGeneration":desktop_generation}));
        self.place()?;
        let mut controls = controls::Controls::default();
        let mut mic = microphone::Forwarding::default();
        if mic_channel {
            let message = if microphone::available(&link) {
                "麦克风通道已就绪。请在「更多」中再次开启麦克风。"
            } else {
                "主机未接受麦克风通道，请检查 Sunshine 麦克风设置。"
            };
            self.notify_player(json!({"type":"status","message":message}));
        }
        let mut stats = Instant::now();
        let mut previous_bytes = None;
        let initial = *output.video.lock().unwrap();
        let mut previous = initial.frames;
        let mut renderer = metrics::Renderer::default();
        let mut submitted = output.surface.submitted_frames();
        let mut size = initial.size;
        let mut last_frame = Instant::now();
        wait = FrameWait::default();
        while self.current() {
            if output.ended.load(Ordering::Acquire) {
                self.notify_player(json!({"type":"reconnecting"}));
                return Ok(Next::LostVideo);
            }
            let video = *output.video.lock().unwrap();
            if video.needs_compatibility() {
                self.notify_player(json!({"type":"desktopPreempt"}));
                controls.release(&mut link)?;
                return Ok(Next::Compatibility);
            }
            if video.size != size {
                mic.stop(self, &mut link, None);
                // The next approval must refer to the newly decoded desktop.
                self.notify_player(json!({"type":"desktopPreempt"}));
                controls.release(&mut link)?;
                black = Default::default();
                desktop_generation += 1;
                self.notify_player(json!({"type":"ready","desktopGeneration":desktop_generation}));
                size = video.size;
                // The first frame in this size is the new baseline. A rate
                // across the boundary would describe two different desktops.
                previous = video.frames;
                submitted = output.surface.submitted_frames();
                previous_bytes = None;
                stats = Instant::now();
                last_frame = stats;
                wait = FrameWait::default();
                renderer.reset();
                self.place()?;
            }
            if stats.elapsed() >= Duration::from_secs(1) {
                let elapsed = stats.elapsed();
                let frames = video.frames.since(previous);
                previous = video.frames;
                let enqueued = output.surface.submitted_frames();
                let submitted_frames = enqueued - submitted;
                submitted = enqueued;
                let new_frame = frames.decoded != 0;
                if new_frame {
                    last_frame = Instant::now();
                    wait = FrameWait::default();
                }
                if last_frame.elapsed() >= Duration::from_secs(12) {
                    self.notify_player(json!({"type":"reconnecting"}));
                    return Ok(Next::LostVideo);
                }
                if wait.request_due(last_frame.elapsed()) {
                    let _ = link.request_keyframe();
                }
                stats = Instant::now();
                let net = link.network_stats().map_err(error)?;
                let bitrate = net.video_mbps(previous_bytes, elapsed);
                previous_bytes = Some(net.video_bytes);
                if watch_desktop
                    && config["viewOnly"] == false
                    && new_frame
                    && black.sample(bitrate.is_some_and(|rate| rate > 3.0), || {
                        output.surface.is_black()
                    })
                {
                    let _ = link.request_keyframe();
                }
                let audio_output = (config["audio"] == true)
                    .then(|| json!({"state":output.surface.audio_status()}));
                let presented = renderer.sample(
                    config["statistics"] == true && self.renderer_visible(),
                    || output.surface.renderer_metrics(),
                );
                let mut event = json!({"type":"stats","width":size.0,"height":size.1,"codec":video.label(),
                    "hdr":false,"chroma444":false,"decoderFallback":compatibility,
                    "audioOutput":audio_output,"blackDesktop":black.confirmed(),
                    "hardware":video.hardware,
                    "loss":net.video_frame_loss_percent,"latency":net.control_rtt_ms,"bitrate":bitrate,
                    "targetBitrate":requested_mbps,"requestedBitrate":requested_mbps});
                frames.report(
                    &mut event,
                    elapsed.as_secs_f64(),
                    submitted_frames,
                    presented,
                );
                self.notify_player(event);
            }
            controls.tick(self, &link, &output, &config)?;
            mic.tick(self, &mut link);
            let mut msg = match rx.recv_timeout(Duration::from_millis(25)) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(_) => return Ok(Next::Closed),
            };
            if !self.current() {
                break;
            }
            if msg["type"] == "focus" && msg["visible"] == false {
                renderer.reset();
            }
            if (msg["type"] == "focus" && msg["active"] != true)
                || (msg["type"] == "configure" && msg["config"]["viewOnly"] != false)
                || msg["type"] == "release"
            {
                mic.stop(self, &mut link, None);
            }
            match msg["type"].as_str() {
                Some("stop") => break,
                Some("microphone") => {
                    if mic.request(self, &mut link, &msg, mic_channel) {
                        controls.release(&mut link)?;
                        self.notify_player(json!({"type":"status","message":"正在重连以准备麦克风通道…"}));
                        return Ok(Next::Microphone(true));
                    }
                }
                Some("reconnect") => return Ok(Next::Restart),
                Some("rebuildDesktop") => {
                    // Consent only covers the desktop and generation that showed the prompt.
                    let stale = || {
                        if !self.current() || output.ended.load(Ordering::Acquire) {
                            return true;
                        }
                        let view = self.view.lock().unwrap();
                        !view.ready
                            || view.desktop_generation != desktop_generation
                            || view.input["config"]["viewOnly"] != false
                            || view.input.get("appId").is_some()
                            || output.video.lock().unwrap().size != size
                    };
                    if !watch_desktop
                        || !black.confirmed()
                        || msg["generation"].as_u64() != Some(desktop_generation)
                        || stale()
                        || !output.surface.is_black()
                    {
                        self.notify_player(
                            json!({"type":"status","message":"桌面状态已变化，已取消重建。"}),
                        );
                        continue;
                    }
                    controls.release(&mut link)?;
                    let apps = host.client.apps().map_err(error)?;
                    let mut desktops = apps.iter().filter(|app| app.is_desktop());
                    if desktops.next().map(|app| app.id) != Some(host.app_id)
                        || desktops.next().is_some()
                        || stale()
                        || !output.surface.is_black()
                    {
                        self.notify_player(
                            json!({"type":"status","message":"主机桌面已变化，已取消重建。"}),
                        );
                        continue;
                    }
                    self.notify_player(json!({"type":"desktopPreempt"}));
                    // Ending video is expected while cancel_checked waits for the host to go idle.
                    host.client
                        .cancel_checked(&host.info.id, host.app_id, || !self.current())?;
                    *recovery = Default::default();
                    return Ok(Next::Restart);
                }
                Some("configure") => {
                    let next = msg["config"].take();
                    let result = validate(&next);
                    let reopen = needs_reopen(&config, &next);
                    if result.is_ok() {
                        if reopen
                            || ["gamepad", "viewOnly", "clipboard", "lockMouse"]
                                .iter()
                                .any(|key| next[*key] != config[*key])
                        {
                            controls.release(&mut link)?;
                        }
                        output.volume.store(volume(&next), Ordering::Release);
                    }
                    self.notify_player(json!({"type":"configReply","requestId":msg["requestId"],
                        "ok":result.is_ok(),"error":result.as_ref().err()}));
                    if result.is_ok() && self.view.lock().unwrap().input["config"] == next {
                        if next["viewOnly"] != config["viewOnly"] {
                            black = Default::default();
                        }
                        if next["statistics"] != config["statistics"] {
                            renderer.reset();
                        }
                        config = next;
                        if reopen {
                            return Ok(Next::Restart);
                        }
                        self.place()?;
                    }
                }
                _ => controls.command(
                    self,
                    &mut link,
                    &output,
                    &mut black,
                    &config,
                    desktop_generation,
                    size,
                    msg,
                )?,
            }
        }
        Ok(Next::Closed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn macos_requests_one_keyframe_per_video_gap() {
        let mut wait = FrameWait::default();
        assert!(!wait.request_due(Duration::from_millis(1999)));
        assert!(wait.request_due(Duration::from_secs(2)));
        assert!(!wait.request_due(Duration::from_secs(11)));
        wait = FrameWait::default();
        assert!(wait.request_due(Duration::from_millis(2100)));
    }
    #[test]
    fn macos_video_counts_failed_payloads_but_averages_only_new_successful_decodes() {
        let mut video = Video::default();
        let decoded = Some((1280, 720, true));
        assert!(video.record(decoded, Duration::from_millis(35)));
        let initial = video.frames;
        assert!(!video.record(None, Duration::from_millis(12)));
        assert_eq!(video.size, (1280, 720));
        let mut empty = json!({});
        video.frames.since(initial).report(&mut empty, 1.0, 0, None);
        assert_eq!(
            empty,
            json!({"receivedFps":1.0, "decodedFps":0.0, "submittedFps":0.0})
        );
        assert!(video.record(decoded, Duration::from_millis(1)));
        assert!(video.record(decoded, Duration::from_millis(4)));
        let mut event = json!({});
        video
            .frames
            .since(initial)
            .report(&mut event, 2.0, 1, Some((0., 1)));
        assert_eq!(
            event,
            json!({"receivedFps":1.5,"decodedFps":1.0,"submittedFps":0.5,
            "decodeMs":2.5,"renderedFps":0.0,"rendererDrops":1})
        );
    }

    #[test]
    fn macos_idle_host_only_finishes_a_previously_playing_remote_app() {
        let mut view = super::super::View {
            input: json!({"appId": 7}),
            ..Default::default()
        };
        assert!(!view.has_played_app());
        assert!(view.accept_player_event(&json!({"type":"ready"})));
        assert!(view.accept_player_event(&json!({"type":"reconnecting"})));
        assert!(view.has_played_app());
        view.input = json!({});
        assert!(!view.has_played_app());
        view.input = json!({"appId": 7});
        view.stopped = true;
        assert!(!view.has_played_app());
    }

    #[test]
    fn macos_launch_classification_preserves_remote_app_recovery_hints() {
        use deskferry_sunshine::Error;
        for reason in [
            Error::Response("launch"),
            Error::Response("sessionUrl0"),
            Error::Timeout("resume"),
        ] {
            let event = launch_failure(&reason);
            assert_eq!(event["type"], "error");
            assert_eq!(event["startCode"], "START_UNCONFIRMED");
        }
        for (reason, code) in [
            (
                Error::NoActiveDisplay { stage: "launch" },
                "NO_ACTIVE_DISPLAY",
            ),
            (Error::NoAppToResume, "NO_APP_TO_RESUME"),
            (
                Error::VirtualTopology { stage: "resume" },
                "DISPLAY_UNAVAILABLE",
            ),
            (
                Error::DisplayDeferred {
                    stage: "launch",
                    recoverable: false,
                },
                "DISPLAY_CONFIG_DEFERRED",
            ),
        ] {
            let event = launch_failure(&reason);
            assert_eq!(event["startCode"], code);
            assert_eq!(event["message"], reason.to_string());
        }
    }

    #[test]
    fn macos_config_rejects_unimplemented_codecs_and_reopens_only_on_transport_changes() {
        let mut cfg = json!({"width":1920,"height":1080,"fps":60,"bitrate":20,"codec":"auto"});
        assert!(validate(&cfg).is_ok());
        let original = cfg.clone();
        cfg["viewOnly"] = json!(true);
        assert!(!needs_reopen(&original, &cfg));
        cfg["fps"] = json!(120);
        assert!(needs_reopen(&original, &cfg));
        for codec in ["hevc", "av1"] {
            let mut changed = original.clone();
            changed["codec"] = json!(codec);
            assert!(validate(&changed).is_ok());
            assert!(needs_reopen(&original, &changed));
        }
        cfg["codec"] = json!("other");
        assert!(validate(&cfg).is_err());
    }

    #[test]
    fn macos_sunshine_sdr_formats_and_bounded_decoder_recovery() {
        assert_eq!(formats("auto", 0x10101, true, true), VIDEO_H264 | VIDEO_HEVC);
        assert_eq!(formats("av1", 0x10101, true, true), VIDEO_H264 | VIDEO_AV1);
        assert_eq!(formats("av1", 0x1000, true, true), VIDEO_H264);
        assert_eq!(formats("av1", 0x10101, true, false), VIDEO_H264);
        assert_eq!(formats("hevc", 0x10101, false, true), VIDEO_H264);
        assert_eq!(formats("auto", 0, true, true), VIDEO_H264);
        assert_eq!(formats("h264", 0x10101, true, true), VIDEO_H264);
        let mut video = Video { format: VIDEO_HEVC, failed_keys: 1, ..Video::default() };
        assert!(!video.needs_compatibility());
        video.failed_keys += 1;
        assert!(video.needs_compatibility());
        video.format = VIDEO_H264;
        assert!(!video.needs_compatibility());
    }
}
