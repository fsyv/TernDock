//! One desktop session per process. The parent owns all chrome,
//! persistence and lifetime. Never write diagnostics or credentials to stdout.
mod benchmark;
mod clipboard;
mod desktop;
mod embedded_input;
mod monitor;
mod native_desktop;
mod playback;
mod recovery_log;
mod session_input;
mod settings;
mod stream;
mod surface;
#[path = "../../windows-system-keys.rs"]
mod system_keys;
mod video_mode;

use crate::clipboard::{
    ClipboardError, ClipboardPayload, ClipboardSync, CopyToken, HOST_PASTE_DELAY, LocalCopyPurpose,
};
use crate::video_mode::Capability;
use deskferry_stream::{
    AGENT_CLIPBOARD_OUTGOING_LIMIT, AgentClipboard, AgentClipboardKind, AudioConfig, Clipboard,
    ClipboardKind, Config, Connection, Cursor, Frame, HOST_CURSOR_SHAPE, Rumble, Sink, Status,
    StreamOptions, VIDEO_H264, VideoConfig,
};
use deskferry_sunshine::{
    ABR_FEEDBACK_INTERVAL, AbrAdjustment, AbrConfiguration, AbrFeedback, AbrSettings,
    ClipboardCapabilities, ClipboardMime, ClipboardReference, Display, DisplayActivity,
    DisplayTarget, DynamicRange, LaunchOptions,
};
use monitor::{Monitor, MonitorWatch};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde::Deserialize;
use serde_json::{Value, json};
use session_input::PendingPaste;
use settings::{Profile, Resolution, Scaling, Settings};
use std::collections::VecDeque;
use std::io::{self, BufRead, Write};
use std::num::NonZeroIsize;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use stream::{Recovery, StreamEvent, StreamSink};
use terndock_desktop_media::audio::AudioOutput;
use terndock_desktop_media::gamepad::Gamepads;
use terndock_desktop_media::input::{InputEvent, InputRouter, MouseButton, PointerMode, VideoRect};
use terndock_desktop_media::microphone::Microphone;
use terndock_desktop_media::video::{self, FrameColor, Video};
use winit::application::ApplicationHandler;
use winit::event::{DeviceEvent, ElementState, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, ControlFlow, EventLoop, EventLoopProxy};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::platform::windows::WindowAttributesExtWindows;
use winit::window::{CustomCursor, Window, WindowId};

static SOUND: std::sync::LazyLock<AudioOutput> = std::sync::LazyLock::new(AudioOutput::default);
static NEXT_STREAM: AtomicU64 = AtomicU64::new(1);
const FIRST_KEYFRAME_DELAY: Duration = Duration::from_secs(2);
const VIDEO_STALL_DELAY: Duration = Duration::from_secs(10);
const VIDEO_KEYFRAME_GRACE: Duration = Duration::from_secs(4);

fn emit(message: Value) {
    recovery_log::event(&message);
    write_event(message);
}

fn write_event(message: Value) {
    let mut out = io::stdout().lock();
    if writeln!(out, "{message}")
        .and_then(|_| out.flush())
        .is_err()
    {
        // The supervisor is gone. Closing the process also releases ClipCursor.
        std::process::exit(1);
    }
}

fn status(message: &str) {
    emit(json!({"type":"status","message":message}));
}

fn validate_configuration(value: Value) -> Result<Settings, String> {
    let config: Settings = serde_json::from_value(value)
        .map_err(|_| "无法解析串流设置，请检查设置或更新播放器。".to_owned())?;
    config.validate()?;
    Ok(config)
}

fn configuration_reply(id: Option<String>, failure: Option<String>) {
    if let Some(id) = id {
        emit(json!({"type":"configReply","requestId":id,"ok":failure.is_none(),"error":failure}));
    } else if let Some(reason) = failure {
        status(&reason);
    }
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
enum Command {
    Start {
        address: String,
        #[serde(rename = "appId")]
        app_id: u32,
        #[serde(default)]
        application: bool,
        pairing: Vec<u8>,
        #[serde(rename = "monitorCenter")]
        monitor_center: Option<[i32; 2]>,
        config: Settings,
    },
    Configure {
        #[serde(rename = "requestId")]
        request_id: Option<String>,
        // Preserve the request ID even when the settings cannot be deserialized.
        #[serde(default)]
        config: Value,
    },
    Focus {
        active: bool,
        visible: Option<bool>,
    },
    Stop,
    Reconnect,
    RebuildDesktop {
        generation: u64,
    },
    Screenshot,
    Release,
    Paste,
    CtrlAltDel,
    DesktopRequest(desktop::Request),
}

enum Event {
    OpeningStream(Arc<StreamSink>),
    Native(u64, StreamEvent),
    Connected(u64, Result<Connection, stream::OpenError>),
    VerifiedDisplay(u64, stream::VerifiedDisplay),
    AbrConfigured(u64, Result<AbrConfiguration, String>),
    AbrFeedback(u64, Result<AbrAdjustment, String>),
    Command(Command),
    DesktopSnapshot(desktop::Snapshot),
    ClipboardDownload(u64, u32, ClipboardPayload),
    ClipboardUpload(u64, CopyToken, Result<ClipboardReference, String>),
}

struct Session {
    proxy: EventLoopProxy<Event>,
    recovery: Recovery,
    settings: Settings,
    rollback: Option<Profile>,
    monitor_center: Option<[i32; 2]>,
    monitor_watch: MonitorWatch,
    window: Option<Window>,
    video: Option<Video>,
    video_size: Option<(u32, u32)>,
    codec: &'static str,
    first_frame: bool,
    ready: bool,
    consecutive_errors: u32,
    retries: playback::Retries,
    opening: Option<playback::Opening>,
    last_frame: Instant,
    keyframe_requested: bool,
    retry_at: Option<Instant>,
    start_retry: Option<stream::StartRetry>,
    start_budget: stream::StartBudget,
    switch_at: Option<Instant>,
    resize_deadline: Option<Instant>,
    sink: Arc<StreamSink>,
    connection: Option<Connection>,
    connect_cancel: Arc<AtomicBool>,
    capture_generation: u64,
    metrics: Metrics,
    benchmark: Option<benchmark::Collector>,
    abr: AdaptiveBitrate,
    input: InputRouter,
    desktop: desktop::State,
    confinement: embedded_input::Confinement,
    focused: bool,
    active: bool,
    visible: bool,
    locked: bool,
    released: bool,
    control: bool,
    shift: bool,
    alt: bool,
    host_cursor_mode: bool,
    host_cursor_visible: bool,
    gamepads: Gamepads,
    microphone: Option<Microphone>,
    clipboard: Option<ClipboardSync>,
    clipboard_owner: u64,
    clipboard_capabilities: ClipboardCapabilities,
    queued_clipboard: Option<(ClipboardPayload, u32)>,
    clipboard_download_id: u64,
    clipboard_upload_id: Option<u64>,
    pending_paste: Option<PendingPaste>,
    suppress_paste_key: bool,
    clipboard_next: Instant,
    ime_composing: bool,
}

struct Metrics {
    active: bool,
    period_start: Instant,
    frames: u32,
    displayed: u64,
    cadence: terndock_desktop_media::video::PresentationCadence,
    submit_times: Vec<Duration>,
    received_at_sample_start: u64,
    dropped_at_sample_start: u64,
    render_time: Duration,
    previous_bytes: Option<u64>,
    black: playback::BlackWatch,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            active: false,
            period_start: Instant::now(),
            frames: 0,
            displayed: 0,
            cadence: Default::default(),
            submit_times: Vec::new(),
            received_at_sample_start: 0,
            dropped_at_sample_start: 0,
            render_time: Duration::ZERO,
            previous_bytes: None,
            black: Default::default(),
        }
    }
}

struct AdaptiveBitrate {
    host_max_kbps: Option<u32>,
    attempted: bool,
    enabled: bool,
    changing: bool,
    pending_configuration: bool,
    sending_feedback: bool,
    current: u32,
    since: Instant,
    frames: u32,
    discarded: u32,
    last_fec_sequence: Option<u32>,
}

impl AdaptiveBitrate {
    fn new() -> Self {
        Self {
            host_max_kbps: None,
            attempted: false,
            enabled: false,
            changing: false,
            pending_configuration: false,
            sending_feedback: false,
            current: 0,
            since: Instant::now(),
            frames: 0,
            discarded: 0,
            last_fec_sequence: None,
        }
    }
}

impl Session {
    fn new(
        proxy: EventLoopProxy<Event>,
        recovery: Recovery,
        settings: Settings,
        monitor_center: Option<[i32; 2]>,
    ) -> Self {
        let now = Instant::now();
        Self {
            sink: Arc::new(StreamSink::new(proxy.clone(), 0)),
            proxy,
            recovery,
            settings,
            rollback: None,
            monitor_center,
            monitor_watch: MonitorWatch::new(None),
            window: None,
            video: None,
            video_size: None,
            codec: "",
            first_frame: false,
            ready: false,
            consecutive_errors: 0,
            retries: playback::Retries::default(),
            opening: None,
            last_frame: now,
            keyframe_requested: false,
            retry_at: None,
            start_retry: None,
            start_budget: stream::StartBudget::default(),
            switch_at: None,
            resize_deadline: None,
            connection: None,
            connect_cancel: Arc::new(AtomicBool::new(false)),
            capture_generation: 0,
            metrics: Metrics::default(),
            benchmark: benchmark::Collector::from_env(),
            abr: AdaptiveBitrate::new(),
            input: InputRouter::default(),
            desktop: desktop::State::default(),
            confinement: embedded_input::Confinement::default(),
            focused: false,
            active: false,
            visible: false,
            locked: false,
            released: false,
            control: false,
            shift: false,
            alt: false,
            host_cursor_mode: false,
            host_cursor_visible: true,
            gamepads: Gamepads::default(),
            microphone: None,
            clipboard: None,
            clipboard_owner: NEXT_STREAM.fetch_add(1, Ordering::Relaxed),
            clipboard_capabilities: ClipboardCapabilities::from_host_features(0),
            queued_clipboard: None,
            clipboard_download_id: 0,
            clipboard_upload_id: None,
            pending_paste: None,
            suppress_paste_key: false,
            clipboard_next: now,
            ime_composing: false,
        }
    }

    fn command(&mut self, events: &ActiveEventLoop, command: Command) {
        if matches!(
            command,
            Command::Paste | Command::CtrlAltDel | Command::Release
        ) {
            self.preempt_desktop();
        }
        match command {
            Command::DesktopRequest(request) => self.desktop_request(request),
            Command::Start { .. } => {}
            Command::Stop => self.close(events),
            Command::RebuildDesktop { generation } => {
                // A confirmation can arrive after the old stream has recovered.
                if !self.ready
                    || self.settings.view_only
                    || !self
                        .recovery
                        .matches_desktop(&self.settings.profile.display_id)
                    || self.capture_generation != generation
                    || !self.metrics.black.confirmed()
                    || self.switch_at.is_some()
                    || self.resize_deadline.is_some()
                    || !self.video.as_mut().is_some_and(Video::is_black)
                {
                    status("画面或会话已变化，已保留当前串流。");
                    return;
                }
                self.retries = playback::Retries::default();
                self.start_budget = stream::StartBudget::default();
                self.recovery
                    .resume_after_interruption(&self.settings.profile);
                self.restart_stream(Some(stream::StartRetry::RebuildDesktop));
            }
            Command::Reconnect => {
                if self.opening.is_some() {
                    status("正在等待主机完成当前连接，请稍候…");
                    return;
                }
                self.retries = playback::Retries::default();
                self.start_budget = stream::StartBudget::default();
                self.restart();
            }
            Command::Configure { request_id, config } => {
                let config = match validate_configuration(config) {
                    Ok(config) => config,
                    Err(err) => return configuration_reply(request_id, Some(err)),
                };
                let previous = self.settings.profile.clone();
                if config.view_only && !self.settings.view_only {
                    // Send key/button releases on the live channel before closing
                    // the input gate. Do not disconnect video or mutate preferences.
                    self.preempt_desktop();
                    self.release_session_input();
                }
                self.settings = config;
                self.apply_controls();
                if previous != self.settings.profile {
                    self.preempt_desktop();
                    // Group rapid preference changes into a single negotiation.
                    self.rollback.get_or_insert(previous);
                    self.switch_at = Some(Instant::now() + Duration::from_millis(200));
                }
                // Acceptance is distinct from successful stream renegotiation.
                // A later video failure still sends the existing rollback patch.
                configuration_reply(request_id, None);
            }
            Command::Focus { active, visible } => {
                // The parent sends focus after it has applied even hidden
                // bounds. At that point MonitorFromWindow can be trusted.
                if self.capture_generation == 0 && self.window.is_some() {
                    self.retry_at = Some(Instant::now());
                }
                // A settings panel takes input focus while the stream is still audible.
                self.visible = visible.unwrap_or(active);
                if !self.visible {
                    self.metrics.cadence.interrupt();
                }
                SOUND.set_muted(!self.visible || !self.settings.audio);
                let was_active = self.active;
                self.active = active && self.visible;
                self.sync_native_focus(!was_active);
            }
            Command::Release => self.release(),
            Command::Paste => self.paste(),
            Command::CtrlAltDel => self.ctrl_alt_del(),
            Command::Screenshot => self.screenshot(),
        }
    }

    fn close(&mut self, events: &ActiveEventLoop) {
        self.disconnect();
        self.window.take();
        events.exit();
    }
}

fn run() -> Result<(), String> {
    let mut first = String::new();
    io::stdin()
        .lock()
        .read_line(&mut first)
        .map_err(|e| e.to_string())?;
    let Command::Start {
        address,
        app_id,
        application,
        pairing,
        monitor_center,
        config,
    } = serde_json::from_str(&first).map_err(|e| e.to_string())?
    else {
        return Err("缺少桌面启动信息。".into());
    };
    config.validate()?;
    let events = embedded_input::event_loop::<Event>()?;
    let proxy = events.create_proxy();
    std::thread::spawn(move || {
        for line in io::stdin().lock().lines().map_while(Result::ok) {
            let Ok(command) = serde_json::from_str::<Command>(&line) else {
                continue;
            };
            let stop = matches!(command, Command::Stop);
            if proxy.send_event(Event::Command(command)).is_err() || stop {
                return;
            }
        }
        let _ = proxy.send_event(Event::Command(Command::Stop));
    });
    status("正在验证基地版 Sunshine 主机…");
    let recovery = Recovery::prepare(&address, app_id, application, &pairing)?;
    let mut session = Session::new(events.create_proxy(), recovery, config, monitor_center);
    events.run_app(&mut session).map_err(|e| e.to_string())
}

fn main() {
    // The Windows loader resolves all native imports before reaching main.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--check-runtime")
    {
        emit(json!({"type":"runtimeReady"}));
        return;
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--native-desktop")
    {
        if let Err(err) = native_desktop::run() {
            write_event(json!({"type":"error","message":err}));
            std::process::exit(1);
        }
        return;
    }
    if let Err(err) = run() {
        emit(json!({"type":"error","message":err}));
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile() -> Value {
        json!({
            "enabled":true, "defaultConnect":true, "port":47989,
            "width":2560,"height":1440, "resolution":"local", "fps":120, "followRefresh":true,
            "openMode":"tab","rememberWindow":true,"scaling":"original","displayId":"TEST-1",
            "quality":"balanced","bitrate":42,"autoBitrate":true,"codec":"av1","hardware":true,
            "hdr":true,"chroma444":false,"gameMode":true,"lockMouse":false,"remoteKeys":true,
            "gamepad":true,"rumble":false,"clipboard":false,"audio":true,"volume":88,
            "microphone":false,"hostAudio":true,"autoReconnect":true,"statistics":true
        })
    }

    #[test]
    fn recognizes_the_parent_commands_and_keeps_each_host_independent() {
        let start = json!({"type":"start","address":"[::1]:47989","appId":812,"pairing":[1,2,3],"config":profile()});
        let Command::Start { app_id, config, .. } = serde_json::from_value(start).unwrap() else {
            panic!("expected start")
        };
        assert_eq!(app_id, 812);
        assert!(config.validate().is_ok());
        assert_eq!(config.profile.codec, settings::CodecPreference::Av1);
        assert!(config.profile.hdr10 && config.profile.host_audio && config.profile.follow_refresh);
        assert!(config.game_mode && !config.lock_mouse && config.remote_keys);
        assert!(!config.view_only);
        let mut other = profile();
        other["volume"] = json!(0);
        other["displayId"] = json!("TEST-2");
        let Command::Configure {
            config: changed, ..
        } = serde_json::from_value(json!({"type":"configure","config":other})).unwrap()
        else {
            panic!("expected configure")
        };
        let changed = validate_configuration(changed).unwrap();
        assert_eq!(changed.volume, 0);
        assert_eq!(config.volume, 88);
        assert_ne!(config.profile.display_id, changed.profile.display_id);
        for name in [
            "release",
            "paste",
            "ctrlAltDel",
            "screenshot",
            "reconnect",
            "stop",
        ] {
            serde_json::from_value::<Command>(json!({"type":name})).unwrap();
        }
        serde_json::from_value::<Command>(json!({"type":"focus","active":false})).unwrap();
    }

    #[test]
    fn view_only_does_not_trigger_renegotiation_or_overwrite_input_preferences() {
        let mut raw = profile();
        raw["lockMouse"] = json!(true);
        raw["clipboard"] = json!(true);
        raw["microphone"] = json!(true);
        let original = validate_configuration(raw.clone()).unwrap();
        for view_only in [true, false] {
            raw["viewOnly"] = json!(view_only);
            let changed = validate_configuration(raw.clone()).unwrap();
            assert_eq!(changed.view_only, view_only);
            assert_eq!(changed.profile, original.profile);
            assert!(changed.gamepad && changed.lock_mouse && changed.remote_keys);
            assert!(changed.clipboard && changed.profile.microphone);
        }
        raw["viewOnly"] = json!("false");
        assert!(validate_configuration(raw).is_err());
    }

    #[test]
    fn malformed_and_out_of_range_edits_keep_their_request_id_for_rejection() {
        for volume in [json!(101), json!("loud")] {
            let mut config = profile();
            config["volume"] = volume;
            let request = json!({"type":"configure","requestId":"test-id","config":config});
            let Command::Configure { request_id, config } =
                serde_json::from_value(request).unwrap()
            else {
                panic!("expected configure")
            };
            assert_eq!(request_id.as_deref(), Some("test-id"));
            assert!(validate_configuration(config).is_err());
        }
    }

    #[test]
    fn rejects_invalid_transport_values_before_entering_the_native_library() {
        for (key, value) in [
            ("width", 321),
            ("height", 8194),
            ("fps", 0),
            ("bitrate", 1001),
            ("volume", 101),
        ] {
            let mut raw = profile();
            raw[key] = json!(value);
            let settings: Settings = serde_json::from_value(raw).unwrap();
            assert!(settings.validate().is_err(), "{key}");
        }
    }

    #[test]
    fn start_accepts_physical_monitor_center_on_negative_coordinates() {
        let start = json!({"type":"start","address":"localhost","appId":4,"pairing":[1,2,3],
            "monitorCenter":[-1920,-1080],"config":profile()});
        let Command::Start { monitor_center, .. } = serde_json::from_value(start).unwrap() else {
            panic!("start expected")
        };
        assert_eq!(monitor_center, Some([-1920, -1080]));
    }

    #[test]
    fn bitrate_uses_real_monitor_host_and_refresh_without_overwriting_preset() {
        let local = Monitor {
            handle: 1,
            size: (3840, 2160),
            refresh: Some(120),
        };
        let mut saved = Profile {
            resolution: Resolution::Local,
            follow_refresh: true,
            ..Default::default()
        };
        let resolved = saved.resolved(Some(local), None);
        assert_eq!(
            (resolved.width, resolved.height, resolved.fps),
            (3840, 2160, 120)
        );
        assert_eq!(resolved.bitrate_kbps(resolved.fps), 113_000);
        assert_eq!(
            (saved.width, saved.height, saved.fps, saved.bitrate),
            (1920, 1080, 60, 20)
        );
        saved.resolution = Resolution::Remote;
        saved.quality = settings::Quality::High;
        let remote = saved.resolved(Some(local), Some((2560, 1440)));
        assert_eq!((remote.width, remote.height, remote.fps), (2560, 1440, 120));
        assert_eq!(remote.bitrate_kbps(remote.fps), 75_000);
        let mut manual = saved;
        manual.auto_bitrate = false;
        manual.bitrate = 32;
        assert_eq!(
            manual
                .resolved(Some(local), Some((3840, 2160)))
                .bitrate_kbps(120),
            32_000
        );
    }
}
