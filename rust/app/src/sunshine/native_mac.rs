//! In-process macOS presentation for the supervised desktop transport.
//! Only TD resolves the NSWindow. The plugin supplies encoded media.
use super::{AppLock, Manager, Session, error};
use base64::{Engine, engine::general_purpose::STANDARD};
use deskferry_stream::macos::Media;
use serde_json::{Value, json};
use std::{
    io::Write,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::Sender;

#[path = "native_mac/controls.rs"]
mod controls;
// Share the Sunshine action validation, pixel mapping and owned-key tracking.
// The Moonlight-specific Action::send is intentionally unused by this adapter.
#[allow(dead_code)]
#[path = "../../../sunshine-player/src/desktop_input.rs"]
mod input;
#[path = "../../../sunshine-player/src/desktop/native_input.rs"]
mod native_input;

pub(super) struct NativeMac {
    session: Arc<Session>,
    sender: Sender<Value>,
    media: Arc<Media>,
    config: Value,
    generation: u64,
    ready: bool,
    visible: bool,
    active: bool,
    focused: bool,
    pad_active: [bool;4],
    user: input::State,
    agent: input::State,
    audio: bool,
    size: Option<(u32, u32)>,
    hardware: bool,
    hevc: bool,
    last_frame: Option<u32>,
    requesting: Option<Instant>,
    errors: u8,
    stats: Stats,
}

struct Stats {
    since: Instant,
    frames: u32,
    submitted: u64,
    bytes: u64,
    decode: Duration,
}

impl Default for Stats {
    fn default() -> Self {
        Self {
            since: Instant::now(),
            frames: 0,
            submitted: 0,
            bytes: 0,
            decode: Duration::ZERO,
        }
    }
}

impl NativeMac {
    pub(super) fn new(session: &Arc<Session>, sender: Sender<Value>) -> Result<Self, String> {
        session.app.state::<AppLock>().require_unlocked()?;
        let media = Arc::new(Media::new().ok_or("无法创建 macOS 远程桌面画面。")?);
        let generation = {
            let mut view = session.view.lock().unwrap();
            if view.stopped {
                return Err("远程桌面已关闭。".into());
            }
            view.surface = Some(media.clone());
            view.desktop_generation
        };
        let viewer = Self {
            session: session.clone(),
            sender,
            media,
            generation,
            config: json!({"viewOnly":true}),
            ready: false,
            visible: false,
            active: false,
            focused: false,
            pad_active: [false;4],
            user: Default::default(),
            agent: Default::default(),
            audio: false,
            size: None,
            hardware: false,
            hevc: false,
            last_frame: None,
            requesting: None,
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
            self.media = next;
            if self.audio {
                self.media.setup_audio(480);
            }
            self.session.place()?;
        }
        self.size = Some(size);
        self.ready = false;
        self.generation += 1;
        self.last_frame = None;
        self.requesting = None;
        self.errors = 0;
        self.stats = Stats::default();
        Ok(())
    }

    pub(super) fn packet(&mut self, tag: u8, data: &[u8]) -> Result<(), String> {
        self.current()?;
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
                if key > 1 || !matches!(bytes, [0, 0, 1, _, ..] | [0, 0, 0, 1, _, ..]) {
                    return Err("视频帧格式不正确。".into());
                }
                self.stats.bytes += bytes.len() as u64;
                if key == 0
                    && (self.requesting.is_some()
                        || self.last_frame.is_none_or(|n| n.wrapping_add(1) != number))
                {
                    return self.request_keyframe();
                }
                let start = Instant::now();
                let Some((w, h, hardware)) =
                    self.media.decode_annex_b(bytes, self.config["hardware"] != false,self.hevc)
                else {
                    self.errors += 1;
                    if self.hevc && self.errors==2 {
                        self.sender.try_send(json!({"type":"videoFallback"}))
                            .map_err(|_|"无法请求兼容画质，请重新连接。")?;
                        return Ok(());
                    }
                    if self.errors >= 8 {
                        return Err("VideoToolbox 无法解码当前视频。".into());
                    }
                    return self.request_keyframe();
                };
                self.stats.decode += start.elapsed();
                self.stats.frames += 1;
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
                    self.size = Some((w, h));
                    if self.ready {
                        self.release_for_resize()?;
                        self.generation += 1;
                        self.emit(json!({"type":"desktopPreempt"}));
                        self.emit(json!({"type":"ready","desktopGeneration":self.generation}));
                    }
                }
                self.report_ready();
                Ok(())
            }
            2 if (1..=1275).contains(&data.len()) => {
                if self.audio && self.visible && self.config["audio"] == true {
                    let volume = self.config["volume"].as_u64().unwrap_or(100).min(100) as u8;
                    self.media.audio(data, volume);
                }
                Ok(())
            }
            _ => Err("远程媒体数据格式不正确。".into()),
        }
    }

    fn report_ready(&mut self) {
        if !self.ready
            && self.visible
            && self.last_frame.is_some()
            && self.media.submitted_frames() != 0
        {
            self.ready = true;
            self.emit(json!({"type":"ready","desktopGeneration":self.generation}));
        }
    }

    pub(super) fn tick(&mut self) -> Result<(), String> {
        self.current()?;
        if self.agent.expired(Instant::now()) {
            self.preempt()?;
        }
        self.report_ready();
        let elapsed = self.stats.since.elapsed().as_secs_f64();
        if elapsed >= 1.0
            && let Some((w, h)) = self.size
        {
            let submitted = self.media.submitted_frames();
            let output = self
                .audio
                .then(|| json!({"state":self.media.audio_status()}));
            // The supervisor adds the negotiated bitrate and link telemetry.
            // Samples may be dropped under backpressure. Input may not.
            let _ = self.sender.try_send(json!({"type":"stats","width":w,"height":h,"hardware":self.hardware,"codec":if self.hevc {"HEVC"}else{"H.264"},
                "hdr":false,"chroma444":false,
                "decodedFps":f64::from(self.stats.frames)/elapsed,
                "submittedFps":submitted.saturating_sub(self.stats.submitted) as f64/elapsed,
                "decodeMs":self.stats.decode.as_secs_f64()*1000.0/f64::from(self.stats.frames.max(1)),
                "bitrate":self.stats.bytes as f64*8.0/elapsed/1_000_000.0,"audioOutput":output}));
            self.stats = Stats {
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
                if !matches!(command["codec"].as_str(),Some("h264"|"hevc")) || command["hdr"]==true || command["chroma444"]==true {
                    return Err("请选择 H.264 或 HEVC 的 SDR 4:2:0 画质。".into());
                }
                self.hevc=command["codec"]=="hevc";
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
                if enabled && !self.audio {
                    self.media.setup_audio(480);
                }
                self.audio = enabled;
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
                if config["viewOnly"] != false || config["lockMouse"] != self.config["lockMouse"] {
                    self.release_all()?;
                } else if config["mcp"] != true {
                    self.release_agent()?;
                }
                let reopen = (config["hardware"] != false) != (self.config["hardware"] != false);
                self.config = config.clone();
                self.emit(json!({"type":"configReply","requestId":command["requestId"],"ok":true}));
                if reopen && let Some(size) = self.size {
                    self.reset(size)?;
                    self.request_keyframe()?;
                } else {
                    self.session.place()?;
                }
            }
            Some("focus") => {
                self.visible = command["visible"]
                    .as_bool()
                    .unwrap_or(command["active"] == true);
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
            Some("manualInput")
                if self.ready && command["desktopGeneration"] == self.generation =>
            {
                self.manual(&command["event"])?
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
