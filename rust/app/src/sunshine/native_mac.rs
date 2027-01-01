//! In-process macOS presentation for the supervised desktop transport.
//! Only TD resolves the NSWindow. The plugin supplies encoded media.
use super::{AppLock, Manager, Session, error, macos::metrics};
use base64::{Engine, engine::general_purpose::STANDARD};
use deskferry_stream::macos::Media;
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Sender;

mod audio;
pub(super) use audio::AppMix;
#[path = "native_mac/controls.rs"]
mod controls;
// Share the Sunshine action validation, pixel mapping and owned-key tracking.
// The Moonlight-specific Action::send is intentionally unused by this adapter.
#[allow(dead_code)]
#[path = "../../../sunshine-player/src/desktop_input.rs"]
mod input;
#[path = "../../../sunshine-player/src/desktop/native_input.rs"]
mod native_input;

pub(super) fn playable(format: &Value, hardware: bool) -> bool {
    format["hdr"] != true && format["chroma444"] != true
        && match format["codec"].as_str() {
            Some("h264" | "hevc") => true,
            Some("av1") => hardware && deskferry_stream::macos::supports_av1(),
            _ => false,
        }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Codec {
    H264,
    Hevc,
    Av1,
}

pub(super) struct NativeMac {
    session: Arc<Session>,
    sender: Sender<Value>,
    media: Arc<Media>,
    config: Value,
    generation: u64,
    video_epoch: u64,
    ready: bool,
    visible: bool,
    active: bool,
    focused: bool,
    edit_menu_only: bool,
    pad_active: [bool;4],
    user: input::State,
    agent: input::State,
    audio: audio::Output,
    size: Option<(u32, u32)>,
    hardware: bool,
    codec: Codec,
    last_frame: Option<u32>,
    requesting: Option<Instant>,
    first_frame: FirstFrame,
    errors: u8,
    stats: Stats,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FrameWait {
    Initial,
    Restore,
}

fn visible_media(view: &super::View, epoch: u64) -> bool {
    accepts_media(view, epoch)
        && view.layout.as_ref().is_some_and(|(_, layout)| layout.visible)
        && !view.adapter_window.as_ref().is_some_and(|e| e["windowState"]["minimized"] == true)
}

fn frame_wait(view: &super::View, epoch: u64, decoded: bool) -> Option<FrameWait> {
    if !visible_media(view, epoch) {
        return None;
    }
    if view.desktop_generation == 0 {
        Some(FrameWait::Initial)
    } else {
        // The transport owns recovery until we actually have an image.
        decoded.then_some(FrameWait::Restore)
    }
}

// Receiving the format clears the transport timeout, but does not prove
// that VideoToolbox or the window has presented a frame. Space retries
// from actual attempts so a suspended Mac never exhausts them in one tick.
#[derive(Default)]
struct FirstFrame {
    since: Option<Instant>,
    retries: u8,
}

impl FirstFrame {
    fn retry(&mut self, now: Instant, wait: Option<FrameWait>) -> Result<bool, String> {
        if wait.is_none() {
            *self = Self::default();
            return Ok(false);
        }
        let delay = match self.retries {
            0 => 1,
            1 => 3,
            _ => 11,
        };
        if now.duration_since(*self.since.get_or_insert(now)) < Duration::from_secs(delay) {
            return Ok(false);
        }
        if self.retries == 2 && wait == Some(FrameWait::Initial) {
            return Err("等待首帧超时。请确认远端屏幕或窗口可见，再重新连接。".into());
        }
        self.since = Some(now);
        // A restored window can be static. Keep retrying just the cached
        // image at a low rate, never end an already established session.
        self.retries = (self.retries + 1).min(2);
        Ok(true)
    }
}

struct Stats {
    since: Instant,
    frames: metrics::Frames,
    renderer: metrics::Renderer,
    submitted: u64,
    bytes: u64,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            frames: Default::default(),
            renderer: Default::default(),
            submitted: 0,
            bytes: 0,
        }
    }
}

// The hub invalidates old media as soon as it sees a pause or replacement
// format. Do not drain a slow decoder's FIFO through the screen or speakers
// while its copy of the control message is still queued.
fn accepts_media(view: &super::View, epoch: u64) -> bool {
    !view.stopped
        && epoch != 0
        && epoch == view.adapter_video_epoch
        && view.adapter_grant.is_some()
        && !view.adapter_pause.as_ref().is_some_and(|p| p["paused"] == true)
}

// A hidden layer intentionally submits no samples. Only a previously
// presented session can become ready from a fresh offscreen decode. Never
// publish a queued frame from before recovery or a newer format announcement.
fn accept_frame(
    view: &mut super::View,
    epoch: u64,
    visible: bool,
    submitted: bool,
    event: &Value,
) -> bool {
    if !accepts_media(view, epoch)
        || (if visible { !submitted } else { view.desktop_generation == 0 })
        || !view.accept_player_event(event)
    {
        return false;
    }
    // A decoded crop may differ from the advertised size. A newly attached
    // WebView must replay the same pixel geometry used by the input mapper.
    if let Some(video) = &mut view.adapter_video {
        video["width"] = event["width"].clone();
        video["height"] = event["height"].clone();
    }
    true
}

impl NativeMac {
    pub(super) fn set_video_epoch(&mut self, epoch: u64) {
        self.video_epoch = epoch;
    }

    pub(super) fn new(session: &Arc<Session>, sender: Sender<Value>) -> Result<Self, String> {
        session.app.state::<AppLock>().require_unlocked()?;
        let media = Arc::new(Media::new().ok_or("无法创建 macOS 远程桌面画面。")?);
        let (generation, mix) = {
            let mut view = session.view.lock().unwrap();
            if view.stopped {
                return Err("远程桌面已关闭。".into());
            }
            view.surface = Some(media.clone());
            (view.desktop_generation, AppMix::for_view(&view))
        };
        let viewer = Self {
            session: session.clone(),
            sender,
            media,
            generation,
            video_epoch: 0,
            config: json!({"viewOnly":true}),
            ready: false,
            visible: false,
            active: false,
            focused: false,
            edit_menu_only: false,
            pad_active: [false;4],
            user: Default::default(),
            agent: Default::default(),
            audio: audio::Output::new(mix),
            size: None,
            hardware: false,
            codec: Codec::H264,
            last_frame: None,
            requesting: None,
            first_frame: FirstFrame::default(),
            errors: 0,
            stats: Default::default(),
        };
        session.place()?;
        Ok(viewer)
    }

    fn emit(&self, message: Value) {
        self.session.handle_output(message, 0);
    }

    fn current(&self) -> Result<(), String> {
        self.session.app.state::<AppLock>().require_unlocked()?;
        let view = self.session.view.lock().unwrap();
        if view.stopped
            || !view
                .surface
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &self.media))
        {
            return Err("远程桌面连接已变化。".into());
        }
        Ok(())
    }

    fn request_keyframe(&mut self) -> Result<(), String> {
        if self
            .requesting
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.sender
                .try_send(json!({"type":"requestKeyframe"}))
                .map_err(error)?;
            self.requesting = Some(Instant::now());
        }
        Ok(())
    }

    // The WebKit input surface survives decoder changes and does not send a
    // second focus event. Release held controls, but preserve its actual focus.
    fn release_for_resize(&mut self) -> Result<(), String> {
        let focused = self.active && self.focused && self.config["viewOnly"] == false;
        self.release_all()?;
        self.focused = focused;
        Ok(())
    }

    // The host can resume the same format without sending another header.
    // Retire the old surface now so even an offscreen reader needs a new key.
    pub(super) fn suspend_video(&mut self) -> Result<(), String> {
        if let Some(size) = self.size {
            self.reset(size)?;
        }
        Ok(())
    }

    // A new format needs a fresh VideoToolbox decoder. Do not let the
    // previous layer's submitted counter acknowledge this generation.
    fn reset(&mut self, size: (u32, u32)) -> Result<(), String> {
        if self.size.is_some() {
            self.release_for_resize()?;
            self.emit(json!({"type":"desktopPreempt"}));
            let next = Arc::new(Media::new().ok_or("无法重新创建远程桌面画面。")?);
            {
                let mut view = self.session.view.lock().unwrap();
                if view.stopped
                    || !view
                        .surface
                        .as_ref()
                        .is_some_and(|s| Arc::ptr_eq(s, &self.media))
                {
                    return Err(input::STALE.into());
                }
                view.ready = false;
                view.surface = Some(next.clone());
            }
            self.media.hide();
            // A video-only format change must not flush the Opus converter
            // or tear down the device currently playing this view's audio.
            self.media = next;
            self.session.place()?;
        }
        self.size = Some(size);
        self.ready = false;
        self.generation += 1;
        self.last_frame = None;
        self.first_frame = FirstFrame::default();
        self.requesting = None;
        self.errors = 0;
        self.stats = Stats::default();
        Ok(())
    }

    pub(super) fn packet(&mut self, tag: u8, data: &[u8]) -> Result<(), String> {
        self.current()?;
        if matches!(tag, 1 | 2)
            && !accepts_media(&self.session.view.lock().unwrap(), self.video_epoch)
        {
            return Ok(());
        }
        match tag {
            0 if data.len() <= 65536 => {
                let cmd: Value = serde_json::from_slice(data).map_err(|_| "无效的媒体参数。")?;
                if !matches!(cmd["type"].as_str(), Some("video" | "audio")) {
                    return Err("远程媒体通道无法更改本机控制权限。".into());
                }
                self.command(&cmd)
            }
            1 if self.size.is_some() && (13..=8 * 1024 * 1024 + 9).contains(&data.len()) => {
                let key = data[0];
                let number = u32::from_be_bytes(data[1..5].try_into().unwrap());
                let bytes = &data[9..];
                if key > 1 || self.codec != Codec::Av1 && !matches!(bytes, [0, 0, 1, _, ..] | [0, 0, 0, 1, _, ..]) {
                    return Err("视频帧格式不正确。".into());
                }
                self.stats.frames.received += 1;
                self.stats.bytes += bytes.len() as u64;
                if key == 0
                    && (self.requesting.is_some()
                        || self.last_frame.is_none_or(|n| n.wrapping_add(1) != number))
                {
                    return self.request_keyframe();
                }
                let start = Instant::now();
                let decoded = match self.codec {
                    Codec::Av1 => self.media.decode_av1(bytes, key == 1),
                    codec => self.media.decode_annex_b(bytes, self.config["hardware"] != false, codec == Codec::Hevc),
                };
                let Some((w, h, hardware)) = decoded else {
                    self.errors += 1;
                    if self.codec != Codec::H264 && self.errors == 2 {
                        self.sender.try_send(json!({"type":"videoFallback"}))
                            .map_err(|_|"无法请求兼容画质，请重新连接。")?;
                        return Ok(());
                    }
                    if self.errors >= 8 {
                        return Err("VideoToolbox 无法解码当前视频。".into());
                    }
                    return self.request_keyframe();
                };
                self.stats.frames.decode += start.elapsed();
                self.stats.frames.decoded += 1;
                self.hardware = hardware;
                // A layer created before the first decoded frame cannot know
                // its original pixel size. Refresh it now, including on resize.
                if self.config["scaling"] == "original"
                    && (self.last_frame.is_none() || self.size != Some((w, h)))
                {
                    self.session.place()?;
                }
                self.last_frame = Some(number);
                self.errors = 0;
                self.requesting = None;
                if self.size != Some((w, h)) {
                    // A decoder may change its cropped size without a new
                    // format packet. Discard the mixed sampling interval.
                    self.stats = Stats {
                        submitted: self.media.submitted_frames(),
                        ..Default::default()
                    };
                    self.size = Some((w, h));
                    if self.ready {
                        self.release_for_resize()?;
                        self.generation += 1;
                        self.emit(json!({"type":"desktopPreempt"}));
                        self.ready = false;
                    }
                }
                self.report_ready();
                Ok(())
            }
            2 if (1..=1275).contains(&data.len()) => {
                self.audio.packet(data);
                Ok(())
            }
            _ => Err("远程媒体数据格式不正确。".into()),
        }
    }

    fn report_ready(&mut self) {
        if self.ready || self.last_frame.is_none() {
            return;
        }
        let Some((width, height)) = self.size else { return };
        let event = json!({"type":"ready","desktopGeneration":self.generation,
            "width":width,"height":height});
        let submitted = self.media.submitted_frames() != 0;
        let accepted = {
            let mut view = self.session.view.lock().unwrap();
            view.surface.as_ref().is_some_and(|s| Arc::ptr_eq(s, &self.media))
                && accept_frame(&mut view, self.video_epoch, self.visible, submitted, &event)
        };
        if accepted {
            self.ready = true;
            self.session.emit(event);
            self.update_window_keys(None);
        }
    }

    pub(super) fn tick(&mut self) -> Result<(), String> {
        self.current()?;
        if self.agent.expired(Instant::now()) {
            self.preempt()?;
        }
        self.report_ready();
        // An offscreen decode may have already set ready. A new decoder
        // still needs its own first submission when the window is restored.
        if self.size.is_some() && self.stats.submitted == 0 {
            let wait = if self.visible && self.media.submitted_frames() == 0 {
                frame_wait(&self.session.view.lock().unwrap(), self.video_epoch, self.last_frame.is_some())
            } else {
                None
            };
            if self.first_frame.retry(Instant::now(), wait)? {
                if self.last_frame.is_none() {
                    self.request_keyframe()?;
                } else {
                    // place schedules the image before posting a redundant
                    // focus notification. A busy command queue is not fatal.
                    let _ = self.session.place();
                }
            }
        }
        let elapsed = self.stats.since.elapsed().as_secs_f64();
        if elapsed >= 1.0
            && let Some((w, h)) = self.size
        {
            let submitted = self.media.submitted_frames();
            let visible = self.visible && self.config["statistics"] == true
                && visible_media(&self.session.view.lock().unwrap(), self.video_epoch);
            let presented = self.stats.renderer.sample(visible, || self.media.renderer_metrics());
            let output = self.audio.status().map(|state| json!({"state": state}));
            // The supervisor adds the negotiated bitrate and link telemetry.
            // Samples may be dropped under backpressure. Input may not.
            let mut event = json!({"type":"stats","width":w,"height":h,"hardware":self.hardware,"codec":match self.codec { Codec::Hevc => "HEVC", Codec::Av1 => "AV1", Codec::H264 => "H.264" },
                "hdr":false,"chroma444":false,
                "bitrate":self.stats.bytes as f64*8.0/elapsed/1_000_000.0,"audioOutput":output});
            if let Some(volume) = self.audio.mix_volume() {
                event["appMix"] = json!({"volume":volume, "viewVolume":self.config["volume"]});
            }
            self.stats.frames.report(&mut event, elapsed, submitted.saturating_sub(self.stats.submitted), presented);
            let _ = self.sender.try_send(event);
            self.stats = Stats {
                renderer: self.stats.renderer,
                submitted,
                ..Default::default()
            };
        }
        Ok(())
    }

    pub(super) fn command(&mut self, command: &Value) -> Result<(), String> {
        self.current()?;
        match command["type"].as_str() {
            Some("preempt") => self.preempt()?,
            Some("video") => {
                if !playable(command, self.config["hardware"] != false) {
                    return Err("此 Mac 无法播放所选格式，请改用 H.264 SDR 4:2:0。".into());
                }
                self.codec = match command["codec"].as_str() {
                    Some("av1") => Codec::Av1,
                    Some("hevc") => Codec::Hevc,
                    _ => Codec::H264,
                };
                let size = (
                    command["width"].as_u64().unwrap_or_default(),
                    command["height"].as_u64().unwrap_or_default(),
                );
                if ![size.0, size.1]
                    .into_iter()
                    .all(|n| (2..=8192).contains(&n) && n.is_multiple_of(2))
                    || !matches!(command["fps"].as_u64(), Some(1..=480))
                {
                    return Err("远程桌面视频参数不正确。".into());
                }
                self.reset((size.0 as u32, size.1 as u32))?;
            }
            Some("audio") => {
                let enabled = command["enabled"].as_bool().ok_or("无效的音频设置。")?;
                self.audio.select(enabled, self.visible, &self.config);
            }
            Some("configure") => {
                let config = &command["config"];
                let valid = config.is_object()
                    && config
                        .get("volume")
                        .is_none_or(|v| matches!(v.as_u64(), Some(0..=100)));
                if !valid {
                    self.emit(json!({"type":"configReply","requestId":command["requestId"],"ok":false,"error":"远程桌面设置不正确。"}));
                    return Ok(());
                }
                if self.config["gamepad"] == true && config["gamepad"] != true {
                    self.detach_pad()?;
                }
                if config["viewOnly"] != false || config["lockMouse"] != self.config["lockMouse"]
                    || config["rawAppKeys"] != self.config["rawAppKeys"]
                    || config["remoteKeys"] != self.config["remoteKeys"]
                {
                    self.release_all()?;
                } else if config["mcp"] != true {
                    self.release_agent()?;
                }
                let reopen = (config["hardware"] != false) != (self.config["hardware"] != false);
                if config["statistics"] != self.config["statistics"] {
                    self.stats.renderer.reset();
                }
                self.config = config.clone();
                self.audio.configure(self.visible, &self.config);
                self.emit(json!({"type":"configReply","requestId":command["requestId"],"ok":true}));
                if reopen && let Some(size) = self.size {
                    self.reset(size)?;
                    self.request_keyframe()?;
                } else {
                    self.session.place()?;
                }
            }
            Some("focus") => {
                let was_visible = self.visible;
                self.visible = command["visible"]
                    .as_bool()
                    .unwrap_or(command["active"] == true);
                if self.visible != was_visible {
                    self.audio.configure(self.visible, &self.config);
                    self.stats.renderer.reset();
                    if self.visible && self.last_frame.is_some() {
                        self.session.place()?;
                    }
                }
                self.active = self.visible && command["active"] == true;
                if !self.active {
                    self.release_user()?;
                }
                self.report_ready();
            }
            Some("release" | "stop") => {
                self.release_all()?;
                if command["type"] == "release" && command["quiet"] != true {
                    self.emit(json!({"type":"release"}));
                }
            }
            Some("screenshot") => {
                let message = self.screenshot().unwrap_or_else(|e| e);
                self.emit(json!({"type":"status","message":message}));
            }
            Some("desktopRequest") => self.desktop(command)?,
            Some("rumble")
                if self.ready
                    && self.focused
                    && self.active
                    && self.config["gamepad"] == true
                    && self.config["rumble"] == true
                    && self.config["viewOnly"] == false
                    && matches!(command["slot"].as_u64(),Some(0..=3))
                    && ["low", "high"]
                        .iter()
                        .all(|&k| matches!(command[k].as_u64(), Some(0..=65535))) =>
            {
                // WebKit owns the gamepad. This is a UI event, not a player
                // state transition accepted by View::accept_player_event.
                self.session.emit(json!({"type":"rumble","slot":command["slot"],
                    "low":command["low"],"high":command["high"]}));
            }
            // Blur may have been queued just before the decoder was replaced.
            // Only releases cross this boundary. A stale focus must never do so.
            Some("manualInput")
                if command["event"]["type"] == "blur"
                    || (self.ready && command["desktopGeneration"] == self.generation) =>
            {
                if command["event"]["type"] == "releaseCapture" {
                    self.release_user()?;
                    self.emit(json!({"type":"release"}));
                } else {
                    self.manual(&command["event"])?;
                }
            }
            _ => {}
        }
        Ok(())
    }

    fn screenshot(&self) -> Result<String, String> {
        let png = self
            .ready
            .then(|| self.media.snapshot())
            .flatten()
            .ok_or(input::STALE)?;
        let dir = dirs::picture_dir()
            .ok_or("找不到图片目录。")?
            .join("TernDock");
        std::fs::create_dir_all(&dir).map_err(error)?;
        let file = dir.join(format!("Desktop-{}.png", uuid::Uuid::new_v4()));
        std::fs::File::create_new(&file)
            .map_err(error)?
            .write_all(&png)
            .map_err(error)?;
        Ok(format!("截图已保存至 {}", file.display()))
    }
}

#[test]
fn macos_first_frame_retries_are_bounded_and_do_not_charge_hidden_time() {
    let initial = Some(FrameWait::Initial);
    let mut wait = FirstFrame::default();
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    assert!(!wait.retry(start, initial).unwrap());
    assert!(wait.retry(at(1), initial).unwrap());
    assert!(!wait.retry(at(2), initial).unwrap());
    assert!(wait.retry(at(4), initial).unwrap());
    assert!(!wait.retry(at(15), None).unwrap());
    assert!(!wait.retry(at(120), initial).unwrap());
    assert!(wait.retry(at(121), initial).unwrap());
    assert!(wait.retry(at(124), initial).unwrap());
    assert!(!wait.retry(at(134), initial).unwrap());
    assert!(wait.retry(at(135), initial).is_err());
}

#[test]
fn macos_new_decoder_recovers_a_static_window_without_expiring_an_existing_session() {
    let mut view = super::View {
        adapter_video_epoch: 2,
        adapter_grant: Some(json!({"permissions":{"input":true}})),
        desktop_generation: 1,
        layout: Some((1, super::Layout { rect: Default::default(), visible: true, focused: true, cutouts: vec![] })),
        ..Default::default()
    };
    assert_eq!(frame_wait(&view, 2, false), None);
    assert_eq!(frame_wait(&view, 1, true), None);
    assert_eq!(frame_wait(&view, 2, true), Some(FrameWait::Restore));
    view.ready = true; // Already accepted the new decoder's offscreen frame.
    let restore = frame_wait(&view, 2, true);
    assert_eq!(restore, Some(FrameWait::Restore));
    let mut wait = FirstFrame::default();
    let start = Instant::now();
    let at = |s| start + Duration::from_secs(s);
    assert!(!wait.retry(start, restore).unwrap());
    for s in [1, 4, 15, 26] {
        assert!(wait.retry(at(s), restore).unwrap());
        assert!(!wait.retry(at(s), restore).unwrap());
    }
    view.adapter_window = Some(json!({"windowState":{"minimized":true}}));
    assert_eq!(frame_wait(&view, 2, true), None);
    view.adapter_window = None;
    view.adapter_pause = Some(json!({"paused":true}));
    assert_eq!(frame_wait(&view, 2, true), None);
    view.adapter_pause = None;
    view.adapter_grant = None;
    assert_eq!(frame_wait(&view, 2, true), None);
}

#[test]
fn macos_hidden_reconfiguration_needs_prior_presentation_and_a_current_frame() {
    let mut view = super::View {
        adapter_video_epoch: 1,
        adapter_grant: Some(json!({"permissions":{"input":true,"assistant":true}})),
        ..Default::default()
    };
    let ready = |n| json!({"type":"ready","desktopGeneration":n,"width":1920,"height":1080});
    view.adapter_video = Some(json!({"type":"video","width":1920,"height":1088}));
    assert!(!accept_frame(&mut view, 1, false, false, &ready(1)));
    assert!(!accept_frame(&mut view, 1, true, false, &ready(1)));
    assert_eq!(view.adapter_video.as_ref().unwrap()["height"], 1088);
    assert!(accept_frame(&mut view, 1, true, true, &ready(1)));
    assert_eq!(view.adapter_video.as_ref().unwrap()["height"], 1080);
    let old_connection = view.connection_id;
    view.ready = false;
    view.adapter_video_epoch = 2;
    assert!(!accepts_media(&view, 1));
    assert!(accepts_media(&view, 2));
    assert!(!accept_frame(&mut view, 1, true, true, &ready(1)));
    view.adapter_pause = Some(json!({"paused":true}));
    assert!(!accepts_media(&view, 2));
    assert!(!accept_frame(&mut view, 2, false, false, &ready(2)));
    view.adapter_pause = None;
    let grant = view.adapter_grant.take();
    assert!(!accept_frame(&mut view, 2, false, false, &ready(2)));
    assert!(!view.ready);
    view.adapter_grant = grant;
    assert!(accept_frame(&mut view, 2, false, false, &ready(2)));
    assert_ne!(old_connection, view.connection_id);
    assert_eq!(view.desktop_generation, 2);
    view.stopped = true;
    assert!(!accept_frame(&mut view, 2, false, false, &ready(2)));
}

impl Drop for NativeMac {
    fn drop(&mut self) {
        let _ = self.release_all();
        self.media.hide();
        if let Ok(mut view) = self.session.view.lock()
            && view
                .surface
                .as_ref()
                .is_some_and(|s| Arc::ptr_eq(s, &self.media))
        {
            view.surface = None;
            view.ready = false;
        }
    }
}
