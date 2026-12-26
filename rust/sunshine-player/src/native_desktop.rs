//! A supervised local renderer. The controller owns transport, authentication,
//! permissions and placement. No plugin code or network endpoints enter here.
use super::*;
use std::sync::mpsc::{Receiver, sync_channel};
mod input;
mod wire;
use wire::{Codec, Command, Controls, Packet};

const OUTPUT: u64 = 1;

enum Signal {
    Packet,
    Snapshot(desktop::Snapshot),
    Saved(Result<std::path::PathBuf, String>),
}

struct Player {
    proxy: EventLoopProxy<Signal>,
    packets: Receiver<io::Result<Packet>>,
    surface: Option<Desktop>,
}

struct Desktop {
    // The decoder must be dropped before its HWND.
    video: Option<Video>,
    codec: Option<Codec>,
    hdr: bool,
    chroma444: bool,
    negotiating_sdr: Option<Instant>,
    size: Option<(u32, u32)>,
    hwnd: NonZeroIsize,
    window: Window,
    proxy: EventLoopProxy<Signal>,
    controls: Controls,
    desktop: desktop::NativeControl,
    input: InputRouter,
    held_keys: input::HeldKeys,
    activation: Option<input::Activation>,
    focus_check: Option<Instant>,
    gamepads: Gamepads,
    confinement: embedded_input::Confinement,
    active: bool,
    visible: bool,
    ready: bool,
    released: bool,
    composing: bool,
    audio_channels: u8,
    saving: bool,
    file_drop: Option<(Instant,u64,Vec<std::path::PathBuf>)>,
    last_frame: Option<u32>,
    last_pts: u32,
    waiting: Option<Instant>,
    failures: u8,
    metrics: Metrics,
    benchmark: Option<benchmark::Collector>,
    received: u64,
    dropped: u64,
    bytes: u64,
}

impl Desktop {
    fn new(events: &ActiveEventLoop, proxy: EventLoopProxy<Signal>) -> Result<Self, String> {
        let (window, hwnd) = surface::create(events, None)?;
        SOUND.set_muted(true);
        write_event(json!({"type":"window","hwnd":hwnd.get()}));
        Ok(Self {
            window,
            hwnd,
            proxy,
            video: None,
            codec: None,
            hdr: false,
            chroma444: false,
            negotiating_sdr: None,
            size: None,
            controls: Controls::default(),
            desktop: Default::default(),
            input: Default::default(),
            held_keys: Default::default(),
            activation: None,
            focus_check: None,
            gamepads: Gamepads::default(),
            confinement: Default::default(),
            active: false,
            visible: false,
            ready: false,
            released: false,
            composing: false,
            audio_channels: 0,
            saving: false,
            file_drop: None,
            last_frame: None,
            last_pts: 0,
            waiting: None,
            failures: 0,
            metrics: Metrics::default(),
            benchmark: benchmark::Collector::native(),
            received: 0,
            dropped: 0,
            bytes: 0,
        })
    }

    fn resize(&mut self) {
        self.activation = None;
        let area = self.window.inner_size();
        self.input.set_video_rect(
            self.size
                .and_then(|size| surface::video_rect(area, size, self.controls.scaling)),
        );
        surface::position_ime(&self.window, &self.input);
        self.update_capture();
    }

    fn request_sdr(&mut self) -> Result<(), String> {
        if self.negotiating_sdr.is_some() {
            return Err("无法切换到兼容画质，请重连并选择 H.264。".into());
        }
        self.video.take();
        self.ready = false;
        self.desktop.release();
        self.sync_input(false);
        self.negotiating_sdr = Some(Instant::now());
        write_event(json!({"type":"videoFallback","codec":"h264"}));
        Ok(())
    }

    fn open(&mut self, codec: Codec, width: u32, height: u32) -> Result<(), String> {
        self.activation = None;
        self.desktop.release();
        self.ready = false;
        self.sync_input(false);
        self.video.take();
        self.desktop.generation += 1;
        let format = codec.format(self.hdr, self.chroma444);
        let hwnd = self.hwnd.get() as *mut _;
        // The surface owns this handle and drops the decoder first.
        if self.hdr || self.chroma444 {
            let caps = unsafe { video::display_capabilities(hwnd, width, height) };
            if (self.hdr && (!self.controls.hardware || !caps.hdr_active
                || caps.hdr10_formats & format as i32 == 0))
                || (self.chroma444 && caps.sdr_444_formats & format as i32 == 0) {
                return self.request_sdr();
            }
        }
        let open = |hardware| unsafe { Video::open(hwnd, width, height, format, hardware) };
        let mut video = match open(self.controls.hardware) {
            Ok(video) => video,
            Err(_) if codec != Codec::H264 || self.chroma444 => return self.request_sdr(),
            Err(_) if self.controls.hardware => open(false).map_err(|err| err.to_string())?,
            Err(err) => return Err(err.to_string()),
        };
        self.negotiating_sdr = None;
        video.configure(self.controls.scaling, self.controls.game_mode);
        self.video = Some(video);
        self.codec = Some(codec);
        self.size = Some((width, height));
        self.last_frame = None;
        self.waiting = None;
        self.failures = 0;
        self.metrics = Metrics::default();
        self.received = 0;
        self.dropped = 0;
        self.bytes = 0;
        self.resize();
        Ok(())
    }

    fn command(&mut self, cmd: Command) -> Result<(), String> {
        match cmd {
            Command::Stop => unreachable!("handled by Player"),
            Command::Preempt => self.desktop.preempt(),
            Command::Video {
                codec,
                hdr,
                chroma444,
                width,
                height,
                ..
            } => {
                self.hdr = hdr;
                self.chroma444 = chroma444;
                self.open(codec, width, height)?;
            }
            Command::Audio { enabled, channels } => {
                if enabled && self.audio_channels != channels {
                    SOUND.stop(OUTPUT);
                    self.audio_channels = 0;
                    let config = AudioConfig {
                        sample_rate: 48000,
                        channels,
                        streams: channels / 2,
                        coupled_streams: channels / 2,
                        samples_per_frame: 480,
                        mapping: (0..channels).collect(),
                    };
                    if let Err(err) = SOUND.setup(OUTPUT, &config) {
                        write_event(json!({"type":"status","message":err.to_string()}));
                        return Ok(());
                    }
                    SOUND.set_volume(f32::from(self.controls.volume) / 100.);
                    SOUND.set_muted(!self.visible || !self.controls.audio);
                } else if !enabled {
                    SOUND.stop(OUTPUT);
                }
                self.audio_channels = if enabled { channels } else { 0 };
            }
            Command::Focus { active, visible } => {
                self.visible = visible.unwrap_or(active);
                if !self.visible {
                    self.metrics.cadence.interrupt();
                }
                let request = active && self.visible && !self.active;
                self.active = active && self.visible;
                // WebView2 can restore focus to the parent after our first SetFocus.
                // Check once after activation settles, never continually reclaim focus.
                if request || !self.active {
                    self.focus_check = request.then(Instant::now);
                }
                if !self.active {
                    self.activation = None;
                }
                SOUND.set_muted(!self.visible || !self.controls.audio);
                self.sync_input(request);
            }
            Command::Release => self.release(),
            Command::Rumble { slot, low, high } => {
                self.sync_input(false);
                if self.controls.gamepad && self.controls.rumble && self.input.is_focused() {
                    let _ = self.gamepads.rumble(terndock_desktop_media::Rumble {
                        slot,
                        low_frequency: low,
                        high_frequency: high,
                    });
                }
            }
            Command::Configure { config, request_id } => {
                self.activation = None;
                if !config.mcp || config.view_only {
                    self.desktop.release();
                }
                let reopen = self.controls.hardware != config.hardware;
                if self.controls.gamepad
                    && (!config.gamepad || (self.controls.rumble && !config.rumble))
                {
                    self.gamepads.reset();
                    if !config.gamepad && self.input.is_focused() {
                        input::detach_pads();
                    }
                }
                if self.controls.local_ime() != config.local_ime() {
                    self.composing = false;
                    self.window.set_ime_allowed(config.local_ime());
                }
                // InputRouter releases its keys when shortcut capture changes.
                if (self.controls.remote_keys && !self.controls.view_only)
                    != (config.remote_keys && !config.view_only)
                {
                    self.held_keys.clear();
                }
                self.controls = config;
                self.desktop.enabled = config.mcp;
                self.configure_input();
                SOUND.set_volume(f32::from(config.volume) / 100.);
                SOUND.set_muted(!self.visible || !config.audio);
                if reopen && let (Some(codec), Some((w, h))) = (self.codec, self.size) {
                    self.open(codec, w, h)?;
                    self.request_keyframe();
                } else if let Some(video) = &mut self.video {
                    video.configure(config.scaling, config.game_mode);
                    self.resize();
                }
                if let Some(id) = request_id {
                    write_event(json!({"type":"configReply","requestId":id,"ok":true}));
                }
            }
            Command::DesktopRequest(request) => {
                let proxy = self.proxy.clone();
                self.sync_input(false);
                self.poll_pads();
                self.desktop.request(
                    request,
                    self.video.as_mut().filter(|_| self.ready),
                    self.controls.view_only,
                    self.input.has_manual_input()
                        || self.gamepads.has_manual_input()
                        || self.composing,
                    move |result| {
                        let _ = proxy.send_event(Signal::Snapshot(result));
                    },
                );
            }
            Command::Screenshot => {
                if self.saving {
                    return Ok(());
                }
                let frame = self
                    .video
                    .as_mut()
                    .filter(|_| self.ready)
                    .and_then(|v| v.snapshot().ok());
                if let Some((w, h, pixels)) = frame {
                    self.saving = true;
                    let proxy = self.proxy.clone();
                    std::thread::spawn(move || {
                        let result = playback::save_screenshot("Desktop", w, h, &pixels);
                        let _ = proxy.send_event(Signal::Saved(result));
                    });
                } else {
                    write_event(json!({"type":"status","message":"尚未收到可截图的画面。"}));
                }
            }
        }
        Ok(())
    }

    fn request_keyframe(&mut self) {
        if self
            .waiting
            .is_none_or(|t| t.elapsed() >= Duration::from_millis(500))
        {
            self.waiting = Some(Instant::now());
            write_event(json!({"type":"requestKeyframe"}));
        }
    }

    fn frame(&mut self, key: bool, number: u32, pts_ms: u32, bytes: &[u8]) -> Result<(), String> {
        if let Some(start) = self.negotiating_sdr {
            if start.elapsed() > Duration::from_secs(10) {
                return Err("未能在限定时间内恢复兼容画质。".into());
            }
            return Ok(());
        }
        let valid = if self.codec == Some(Codec::Av1) { wire::obu(bytes) } else { wire::annex_b(bytes) };
        if !valid { return Err("视频帧与协商格式不匹配。".into()); }
        let Some(video) = &mut self.video else {
            return Err("未收到远程桌面视频配置。".into());
        };
        self.received += 1;
        self.bytes += bytes.len() as u64;
        let gap = self.last_frame.is_none_or(|n| n.wrapping_add(1) != number);
        if self.waiting.is_some() || gap {
            if !key {
                self.dropped += 1;
                self.request_keyframe();
                return Ok(());
            }
            if self.last_frame.is_some() {
                video.reset();
            }
            self.waiting = None;
        }
        self.last_frame = Some(number);
        self.last_pts = pts_ms;
        let area = self.window.inner_size();
        let visible = self.visible && embedded_input::visible(self.hwnd);
        let (w, h) = if visible {
            (area.width, area.height)
        } else {
            (0, 0)
        };
        let before = video.presentation_counts();
        let start = Instant::now();
        let color = FrameColor { hdr_active: self.hdr, color_space: if self.hdr { 2 } else { 1 } };
        let count = match video.submit_with_color(bytes, w, h, 0, color) {
            Ok(n) => n,
            Err(err) => {
                self.failures += 1;
                self.dropped += 1;
                if self.failures >= 8 {
                    if self.codec != Some(Codec::H264) || self.chroma444 {
                        return self.request_sdr();
                    }
                    return Err(err.to_string());
                }
                self.request_keyframe();
                return Ok(());
            }
        };
        if count == 0 {
            return Ok(());
        }
        self.failures = 0;
        self.metrics
            .record_decode(count, start.elapsed(), self.benchmark.is_some());
        let after = video.presentation_counts();
        if visible {
            self.metrics
                .record_present(before, after, self.benchmark.is_some());
        } else {
            self.metrics.cadence.interrupt();
        }
        if let Some(size) = video.presented_size()
            && Some(size) != self.size
        {
            self.size = Some(size);
            self.ready = false;
            self.desktop.release();
            self.desktop.generation += 1;
            self.sync_input(false);
            self.resize();
        }
        if !self.ready && visible && after.presented() > before.presented() {
            self.ready = true;
            write_event(json!({"type":"ready","desktopGeneration":self.desktop.generation}));
            self.sync_input(true);
        }
        Ok(())
    }

    fn stats(&mut self, now: Instant) {
        let elapsed = now - self.metrics.period_start;
        let (Some(video), Some(codec), Some((width, height))) =
            (&self.video, self.codec, self.size)
        else {
            return;
        };
        if elapsed < Duration::from_secs(1) {
            return;
        }
        let seconds = elapsed.as_secs_f64();
        let hardware = video.hardware();
        let bitrate = self.bytes as f64 * 8.0 / seconds / 1_000_000.0;
        let decoded = self.metrics.frames;
        let displayed = self.metrics.displayed;
        write_event(json!({"type":"stats","fps":displayed as f64 / seconds,
            "receivedFps":self.received as f64 / seconds,"bitrate":bitrate,
            "decodeMs":self.metrics.render_time.as_secs_f64() * 1000.0 / f64::from(decoded.max(1)),
            "width":width,"height":height,"codec":codec.label(),"hardware":hardware,
            "hdr":self.hdr,"chroma444":self.chroma444,
            "skipped":u64::from(decoded).saturating_sub(displayed),"droppedBeforeDecode":self.dropped,
            "presentationMs":self.last_pts,"audioOutput":SOUND.status(OUTPUT)}));
        if let Some(collector) = &mut self.benchmark {
            let mut sample = self.metrics.sample(
                elapsed,
                self.received,
                self.dropped,
                None,
                (width, height),
                hardware,
            );
            sample["videoMbps"] = json!(bitrate);
            if !collector.append(sample) {
                self.benchmark = None;
            }
        }
        self.received = 0;
        self.dropped = 0;
        self.bytes = 0;
        self.metrics.frames = 0;
        self.metrics.displayed = 0;
        self.metrics.render_time = Duration::ZERO;
        self.metrics.submit_times.clear();
        self.metrics.period_start = now;
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        self.active = false;
        self.sync_input(false);
        self.desktop.release();
        SOUND.stop(OUTPUT);
    }
}

impl ApplicationHandler<Signal> for Player {
    fn resumed(&mut self, events: &ActiveEventLoop) {
        if self.surface.is_none() {
            match Desktop::new(events, self.proxy.clone()) {
                Ok(surface) => self.surface = Some(surface),
                Err(message) => {
                    write_event(json!({"type":"error","message":message}));
                    events.exit();
                }
            }
        }
    }

    fn user_event(&mut self, events: &ActiveEventLoop, signal: Signal) {
        let Some(surface) = &mut self.surface else {
            return;
        };
        let result = match signal {
            Signal::Saved(result) => {
                surface.saving = false;
                let message = match result {
                    Ok(path) => format!("截图已保存到 {}", path.display()),
                    Err(err) => format!("无法保存截图。{err}"),
                };
                return write_event(json!({"type":"status","message":message}));
            }
            Signal::Snapshot(snapshot) => {
                return surface
                    .desktop
                    .complete(snapshot, surface.size.filter(|_| surface.ready));
            }
            Signal::Packet => match self.packets.try_recv() {
                Ok(Ok(Packet::Control(Command::Stop))) | Err(_) => return events.exit(),
                Ok(Ok(Packet::Control(command))) => surface.command(command),
                Ok(Ok(Packet::Audio(bytes))) => {
                    if surface.audio_channels != 0 {
                        SOUND.submit(OUTPUT, &bytes);
                    }
                    return;
                }
                Ok(Ok(Packet::Video {
                    key,
                    number,
                    pts_ms,
                    bytes,
                })) => surface.frame(key, number, pts_ms, &bytes),
                Ok(Err(e)) if e.kind() == io::ErrorKind::UnexpectedEof => return events.exit(),
                Ok(Err(_)) => Err("远程桌面数据格式不正确。".into()),
            },
        };
        if let Err(message) = result {
            write_event(json!({"type":"error","message":message}));
            events.exit();
        }
    }

    fn window_event(&mut self, events: &ActiveEventLoop, _: WindowId, event: WindowEvent) {
        let Some(surface) = &mut self.surface else {
            return;
        };
        match event {
            WindowEvent::CloseRequested | WindowEvent::Destroyed => {
                self.surface.take();
                events.exit();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => surface.resize(),
            WindowEvent::Moved(_) => surface.update_capture(),
            WindowEvent::DroppedFile(path) if surface.visible && surface.ready => {
                // Winit delivers one event per path. Keep the batch scoped to
                // one renderer generation and ask the local owner once.
                let generation=surface.desktop.generation;
                let drop=surface.file_drop.get_or_insert_with(||(Instant::now(),generation,Vec::new()));
                if drop.1==generation && drop.2.len()<=2048 {
                    drop.0=Instant::now();
                    drop.2.push(path);
                }
            }
            event => surface.window_input(event),
        }
    }

    fn device_event(&mut self, _: &ActiveEventLoop, _: winit::event::DeviceId, event: DeviceEvent) {
        if let Some(surface) = &mut self.surface
            && let DeviceEvent::MouseMotion { delta } = event
        {
            surface.relative_motion(delta);
        }
    }

    fn about_to_wait(&mut self, events: &ActiveEventLoop) {
        if let Some(surface) = &mut self.surface {
            let now = Instant::now();
            let retry = input::focus_retry(&mut surface.focus_check, now);
            surface.sync_input(retry);
            let poll_pads = surface.poll_pads();
            if surface.file_drop.as_ref().is_some_and(|(at,..)|at.elapsed()>=Duration::from_millis(60))
                && let Some((_,generation,paths))=surface.file_drop.take()
                && surface.ready && surface.visible && generation==surface.desktop.generation {
                if paths.len()>2048 || paths.iter().any(|p|p.to_str().is_none()) {
                    write_event(json!({"type":"status","message":"文件数量过多或文件名不受支持，请分批选择。"}));
                }else{
                    write_event(json!({"type":"localFileDrop","desktopGeneration":generation,"paths":paths}));
                }
            }
            surface.desktop.expire(now);
            surface.stats(now);
            events.set_control_flow(ControlFlow::WaitUntil(
                now + Duration::from_millis(if poll_pads { 4 } else if surface.focus_check.is_some() { 20 } else { 100 }),
            ));
        }
    }
}

pub(super) fn run() -> Result<(), String> {
    let events = embedded_input::event_loop::<Signal>()?;
    let proxy = events.create_proxy();
    // Bound the work queued on the UI thread even if the decoder slows down.
    let (tx, packets) = sync_channel(3);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        loop {
            let packet = wire::read(&mut stdin);
            let stop = matches!(packet, Err(_) | Ok(Packet::Control(Command::Stop)));
            if tx.send(packet).is_err() || proxy.send_event(Signal::Packet).is_err() || stop {
                return;
            }
        }
    });
    let mut player = Player {
        proxy: events.create_proxy(),
        packets,
        surface: None,
    };
    events.run_app(&mut player).map_err(|e| e.to_string())
}
