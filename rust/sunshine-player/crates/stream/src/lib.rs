//! Rust ownership and typed callbacks for the Windows-buildable Moonlight core.

use std::{
    ffi::{CString, c_char, c_int, c_void},
    fmt,
    panic::{AssertUnwindSafe, catch_unwind},
    ptr::{self, NonNull},
    slice,
    sync::Arc,
};

mod black_watch;
pub use black_watch::BlackWatch;
mod clipboard_agent;
mod gamepad;
#[cfg(target_os = "macos")]
pub mod macos;
#[cfg(any(target_os = "macos", test))]
mod macos_audio;
mod microphone;
pub use clipboard_agent::{AGENT_CLIPBOARD_OUTGOING_LIMIT, AgentClipboard, AgentClipboardKind};
pub use gamepad::{GamepadState, Rumble, TriggerRumble};
pub use microphone::{
    MIC_BITRATE, MIC_CHANNELS, MIC_FRAME_SAMPLES, MIC_OPUS_MAX_BYTES, MIC_SAMPLE_RATE,
    MicrophoneInfo,
};

pub const VIDEO_H264: i32 = 0x0001;
pub const VIDEO_HEVC: i32 = 0x0100;
pub const VIDEO_AV1: i32 = 0x1000;
pub const HOST_CURSOR_SHAPE: u32 = 0x40;
pub const KEY_FLAG_NON_NORMALIZED: u8 = 0x01;

/// Calculate after resolving "follow screen" and refresh rate, never from
/// an old fixed preset. Keep the host editor preview in domain/sunshine.ts in sync.
pub fn automatic_bitrate_mbps(
    width: u32,
    height: u32,
    fps: u32,
    quality_factor: f64,
    chroma_444: bool,
) -> u32 {
    let pixels = f64::from(width) * f64::from(height);
    let refresh = f64::from(fps) / 60.0;
    let frame_factor = if fps <= 60 { refresh } else { refresh.sqrt() };
    let chroma = if chroma_444 { 2.0 } else { 1.0 };
    let mbps = 20.0 * pixels / (1920.0 * 1080.0) * frame_factor * quality_factor * chroma;
    mbps.round().clamp(2.0, 500.0) as u32
}

pub struct Config {
    pub host: String,
    pub app_version: String,
    pub gfe_version: Option<String>,
    pub rtsp_url: String,
    pub server_codec_modes: u32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_kbps: u32,
    pub remote_input_key: [u8; 16],
    pub remote_input_iv: [u8; 16],
    pub audio: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamOptions {
    pub video_formats: i32,
    pub microphone: bool,
    /// None retains host defaults. Some(-1) opts into automatic FEC,
    /// and Some(0..=100) requests a fixed percentage.
    pub video_fec_percentage: Option<i8>,
}

impl Default for StreamOptions {
    fn default() -> Self {
        Self {
            video_formats: VIDEO_H264,
            microphone: false,
            video_fec_percentage: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoConfig {
    pub format: i32,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
}

#[derive(Clone, Copy, Debug)]
pub struct Frame<'a> {
    pub data: &'a [u8],
    pub number: u32,
    pub keyframe: bool,
    pub presentation_ms: u32,
    pub receive_ms: u64,
    pub enqueue_ms: u64,
    pub host_processing_tenths_ms: u16,
    pub color_space: u8,
    pub hdr_active: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AudioConfig {
    pub sample_rate: u32,
    pub channels: u8,
    pub streams: u8,
    pub coupled_streams: u8,
    pub samples_per_frame: u32,
    pub mapping: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
pub struct NetworkStats {
    pub video_bytes: u64,
    pub video_frame_loss_percent: f64,
    pub control_rtt_ms: Option<u32>,
    pub control_rtt_variance_ms: Option<u32>,
    pub fec_packet_sample: Option<FecPacketSample>,
}

impl NetworkStats {
    /// Rate of received video RTP packets, not the configured encoder target.
    pub fn video_mbps(&self, previous: Option<u64>, elapsed: std::time::Duration) -> Option<f64> {
        let delta = self.video_bytes.checked_sub(previous?)?;
        (!elapsed.is_zero()).then(|| delta as f64 * 8.0 / elapsed.as_secs_f64() / 1_000_000.0)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FecPacketSample {
    pub sequence: u32,
    pub data_packets: u32,
    pub missing_packets: u32,
}

impl FecPacketSample {
    /// Missing data packets before recovery, as a percentage of the sample.
    pub fn percent(self) -> f64 {
        100.0 * f64::from(self.missing_packets) / f64::from(self.data_packets)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Status {
    StageStarting(i32),
    StageComplete(i32),
    StageFailed { stage: i32, code: i32 },
    Connected,
    Terminated(i32),
    NetworkQuality(i32),
    ResolutionChanged { width: u32, height: u32 },
}

#[derive(Clone, Copy, Debug)]
pub struct Cursor<'a> {
    pub visible: bool,
    pub has_shape: bool,
    pub shape_id: u32,
    pub width: u16,
    pub height: u16,
    pub hotspot_x: i16,
    pub hotspot_y: i16,
    pub bgra: &'a [u8],
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum ClipboardKind {
    Empty = 0,
    Text = 1,
    Png = 2,
}

#[derive(Clone, Copy, Debug)]
pub struct Clipboard<'a> {
    pub kind: ClipboardKind,
    pub data: &'a [u8],
    pub item_id: u64,
    pub content_hash: u64,
    pub snapshot: bool,
}

/// Callbacks run on the connection, audio, video, and control threads. Return promptly
/// and post session commands to the owning thread. Stopping synchronously from a callback
/// would wait for that same callback to return.
pub trait Sink: Send + Sync + 'static {
    fn video_setup(&self, _config: VideoConfig) -> bool {
        true
    }
    fn video(&self, _frame: Frame<'_>) -> bool {
        true
    }
    fn audio_setup(&self, _config: AudioConfig) -> bool {
        true
    }
    /// An empty slice means a concealed packet should be produced by the Opus decoder.
    fn audio(&self, _packet: &[u8]) {}
    fn status(&self, _status: Status) {}
    fn cursor(&self, _cursor: Cursor<'_>) {}
    fn clipboard(&self, _clipboard: Clipboard<'_>) {}
    fn clipboard_raw(&self, _packet: &[u8]) {}
    fn rumble(&self, _effect: Rumble) {}
    fn rumble_triggers(&self, _effect: TriggerRumble) {}
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum StreamError {
    Invalid(&'static str),
    Allocation,
    Closed,
    Start(i32),
    Command(i32),
}

impl fmt::Display for StreamError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(field) => write!(formatter, "invalid stream {field}"),
            Self::Allocation => formatter.write_str("could not allocate stream state"),
            Self::Closed => formatter.write_str("stream is closed"),
            Self::Start(code) => write!(formatter, "Moonlight connection failed ({code})"),
            Self::Command(code) => write!(formatter, "Moonlight command failed ({code})"),
        }
    }
}

impl std::error::Error for StreamError {}

/// Owns a single Moonlight connection. Commands and shutdown are serialized by the owner.
pub struct Connection {
    handle: Option<NonNull<c_void>>,
    _sink: Box<Arc<dyn Sink>>,
    gamepads: [Option<GamepadState>; gamepad::SLOTS],
}

// C owns stable connection state and uses it only from joined transport workers.
// The Rust owner can move between threads, but is deliberately not Sync.
unsafe impl Send for Connection {}

impl Connection {
    pub fn start(config: Config, sink: Arc<dyn Sink>) -> Result<Self, StreamError> {
        Self::start_with_video_formats(config, sink, VIDEO_H264)
    }

    pub fn start_with_video_formats(
        config: Config,
        sink: Arc<dyn Sink>,
        video_formats: i32,
    ) -> Result<Self, StreamError> {
        Self::start_with_options(
            config,
            sink,
            StreamOptions {
                video_formats,
                ..StreamOptions::default()
            },
        )
    }

    pub fn start_with_options(
        config: Config,
        sink: Arc<dyn Sink>,
        stream_options: StreamOptions,
    ) -> Result<Self, StreamError> {
        fn positive(value: u32, field: &'static str) -> Result<i32, StreamError> {
            i32::try_from(value)
                .ok()
                .filter(|&value| value > 0)
                .ok_or(StreamError::Invalid(field))
        }
        fn c_string(value: String, field: &'static str) -> Result<CString, StreamError> {
            if value.is_empty() {
                return Err(StreamError::Invalid(field));
            }
            CString::new(value).map_err(|_| StreamError::Invalid(field))
        }

        let host = c_string(config.host, "host")?;
        let version = c_string(config.app_version, "app version")?;
        let gfe = config
            .gfe_version
            .filter(|s| !s.is_empty())
            .map(|s| c_string(s, "GFE version"))
            .transpose()?;
        let rtsp = c_string(config.rtsp_url, "RTSP URL")?;
        if stream_options.video_formats == 0 {
            return Err(StreamError::Invalid("video formats"));
        }
        if stream_options
            .video_fec_percentage
            .is_some_and(|value| !(-1..=100).contains(&value))
        {
            return Err(StreamError::Invalid("FEC preference"));
        }

        let options = NativeConfig {
            host: host.as_ptr(),
            app_version: version.as_ptr(),
            gfe_version: gfe.as_ref().map_or(ptr::null(), |s| s.as_ptr()),
            rtsp_url: rtsp.as_ptr(),
            server_codec_modes: config.server_codec_modes,
            width: positive(config.width, "width")?,
            height: positive(config.height, "height")?,
            fps: positive(config.fps, "frame rate")?,
            bitrate_kbps: positive(config.bitrate_kbps, "bitrate")?,
            remote_input_key: config.remote_input_key,
            remote_input_iv: config.remote_input_iv,
            audio: config.audio.into(),
            video_formats: stream_options.video_formats,
            microphone: stream_options.microphone.into(),
            video_fec_percentage: stream_options.video_fec_percentage.unwrap_or(-2).into(),
        };
        let mut sink = Box::new(sink);
        // The boxed Arc remains at the same address until all native threads exit.
        let user = ptr::from_mut(sink.as_mut()).cast();
        let handle = NonNull::new(unsafe { deskferry_stream_new(CALLBACKS, user) })
            .ok_or(StreamError::Allocation)?;
        let result = unsafe { deskferry_stream_start(handle.as_ptr(), &options) };
        if result != 0 {
            // LiStartConnectionCtx joins work performed before returning an error.
            unsafe {
                deskferry_stream_free(handle.as_ptr());
            }
            return Err(StreamError::Start(result));
        }
        Ok(Self {
            handle: Some(handle),
            _sink: sink,
            gamepads: [None; gamepad::SLOTS],
        })
    }

    pub fn shutdown(&mut self) {
        if self.handle.is_some() {
            let _ = self.release_gamepads();
        }
        if let Some(handle) = self.handle.take() {
            unsafe {
                deskferry_stream_stop(handle.as_ptr());
                deskferry_stream_free(handle.as_ptr());
            }
        }
    }

    pub fn mouse_position(
        &self,
        x: i16,
        y: i16,
        width: i16,
        height: i16,
    ) -> Result<(), StreamError> {
        if width <= 0 || height <= 0 || !(0..width).contains(&x) || !(0..height).contains(&y) {
            return Err(StreamError::Invalid("pointer position"));
        }
        self.command(|s| unsafe { deskferry_stream_mouse_position(s, x, y, width, height) })
    }

    pub fn mouse_move(&self, dx: i16, dy: i16) -> Result<(), StreamError> {
        self.command(|s| unsafe { deskferry_stream_mouse_move(s, dx, dy) })
    }

    /// Buttons 1–5 are left, middle, right, X1, and X2.
    pub fn mouse_button(&self, button: u8, down: bool) -> Result<(), StreamError> {
        if !(1..=5).contains(&button) {
            return Err(StreamError::Invalid("mouse button"));
        }
        self.command(|s| unsafe { deskferry_stream_mouse_button(s, button.into(), down.into()) })
    }

    /// A hardware detent amounts to 120 units. Positive vertical means up.
    pub fn scroll(&self, vertical: i16, horizontal: i16) -> Result<(), StreamError> {
        self.command(|s| unsafe { deskferry_stream_scroll(s, vertical, horizontal) })
    }

    /// Accepts a Windows virtual key and Moonlight modifier flags (Shift 1, Ctrl 2, Alt 4,
    /// Win 8, extended scancode 16).
    pub fn key(&self, vk: u16, down: bool, modifiers: u8) -> Result<(), StreamError> {
        self.key_with_flags(vk, down, modifiers, 0)
    }

    /// Set KEY_FLAG_NON_NORMALIZED when skipping the standard US scancode mapping.
    pub fn key_with_flags(
        &self,
        vk: u16,
        down: bool,
        modifiers: u8,
        flags: u8,
    ) -> Result<(), StreamError> {
        if vk == 0 || vk > 0xff {
            return Err(StreamError::Invalid("virtual key"));
        }
        self.command(|s| unsafe { deskferry_stream_key(s, vk, down.into(), modifiers, flags) })
    }

    pub fn text(&self, text: &str) -> Result<(), StreamError> {
        if text.is_empty() {
            return Ok(());
        }
        let length = u32::try_from(text.len()).map_err(|_| StreamError::Invalid("text length"))?;
        self.command(|s| unsafe { deskferry_stream_text(s, text.as_ptr().cast(), length) })
    }

    pub fn host_features(&self) -> Result<u32, StreamError> {
        Ok(unsafe { deskferry_stream_host_features(self.native()?) })
    }

    pub fn set_local_cursor(&self, local: bool) -> Result<(), StreamError> {
        self.command(|s| unsafe { deskferry_stream_cursor_mode(s, local.into()) })
    }

    pub fn set_clipboard_owner(&self, owner: bool) -> Result<(), StreamError> {
        self.command(|s| unsafe { deskferry_stream_clipboard_owner(s, owner.into()) })
    }

    pub fn send_clipboard(&self, kind: ClipboardKind, bytes: &[u8]) -> Result<(), StreamError> {
        if kind == ClipboardKind::Empty || bytes.is_empty() {
            return Err(StreamError::Invalid("clipboard item"));
        }
        let length =
            u32::try_from(bytes.len()).map_err(|_| StreamError::Invalid("clipboard length"))?;
        self.command(|s| unsafe {
            deskferry_stream_clipboard_item(s, kind as u8, bytes.as_ptr(), length)
        })
    }

    /// Sends a Foundation Sunshine clipboard-agent v1 frame.
    pub fn send_clipboard_raw(&self, bytes: &[u8]) -> Result<(), StreamError> {
        let length =
            i32::try_from(bytes.len()).map_err(|_| StreamError::Invalid("clipboard length"))?;
        self.command(|s| unsafe { deskferry_stream_clipboard_raw(s, bytes.as_ptr(), length) })
    }

    pub fn send_agent_clipboard(&self, frame: AgentClipboard<'_>) -> Result<(), StreamError> {
        self.send_clipboard_raw(&frame.encode()?)
    }

    pub fn request_keyframe(&self) -> Result<(), StreamError> {
        unsafe {
            deskferry_stream_request_keyframe(self.native()?);
        }
        Ok(())
    }

    /// The host must support the Foundation Sunshine dynamic-parameter extension.
    /// A successful result indicates transmission, not confirmation by the host.
    pub fn set_bitrate(&self, kbps: u32) -> Result<(), StreamError> {
        let kbps = i32::try_from(kbps).map_err(|_| StreamError::Invalid("bitrate"))?;
        self.command(|s| unsafe { deskferry_stream_set_bitrate(s, kbps) })
    }

    /// The resulting ResolutionChanged event confirms whether the host applied the request.
    pub fn set_resolution(&self, width: u32, height: u32) -> Result<(), StreamError> {
        let width = i32::try_from(width).map_err(|_| StreamError::Invalid("width"))?;
        let height = i32::try_from(height).map_err(|_| StreamError::Invalid("height"))?;
        self.command(|s| unsafe { deskferry_stream_set_resolution(s, width, height) })
    }

    pub fn network_stats(&self) -> Result<NetworkStats, StreamError> {
        let stats = unsafe { deskferry_stream_network_stats(self.native()?) };
        Ok(NetworkStats {
            video_bytes: stats.video_bytes,
            video_frame_loss_percent: stats.video_frame_loss_percent,
            control_rtt_ms: (stats.has_rtt != 0).then_some(stats.control_rtt_ms),
            control_rtt_variance_ms: (stats.has_rtt != 0).then_some(stats.control_rtt_variance_ms),
            fec_packet_sample: (stats.has_fec_feedback != 0
                && stats.fec_data_packets > 0
                && stats.fec_missing_packets <= stats.fec_data_packets)
                .then_some(FecPacketSample {
                    sequence: stats.fec_sequence,
                    data_packets: stats.fec_data_packets,
                    missing_packets: stats.fec_missing_packets,
                }),
        })
    }

    fn native(&self) -> Result<*mut c_void, StreamError> {
        self.handle.map(NonNull::as_ptr).ok_or(StreamError::Closed)
    }

    fn command(&self, call: impl FnOnce(*mut c_void) -> i32) -> Result<(), StreamError> {
        let native = self.native()?;
        // Some upstream context-aware input functions also use compatibility
        // macros which read the selected session from thread-local storage.
        let _scope = NativeScope(unsafe { deskferry_stream_enter_scope(native) });
        let result = call(native);
        if result == 0 {
            Ok(())
        } else {
            Err(StreamError::Command(result))
        }
    }
}

struct NativeScope(*mut c_void);

impl Drop for NativeScope {
    fn drop(&mut self) {
        unsafe { deskferry_stream_leave_scope(self.0) }
    }
}

impl Drop for Connection {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[repr(C)]
struct NativeConfig {
    host: *const c_char,
    app_version: *const c_char,
    gfe_version: *const c_char,
    rtsp_url: *const c_char,
    server_codec_modes: u32,
    width: c_int,
    height: c_int,
    fps: c_int,
    bitrate_kbps: c_int,
    remote_input_key: [u8; 16],
    remote_input_iv: [u8; 16],
    audio: c_int,
    video_formats: c_int,
    microphone: c_int,
    video_fec_percentage: c_int,
}

#[repr(C)]
struct NativeNetworkStats {
    video_bytes: u64,
    video_frame_loss_percent: f64,
    control_rtt_ms: u32,
    control_rtt_variance_ms: u32,
    has_rtt: i32,
    fec_sequence: u32,
    fec_data_packets: u32,
    fec_missing_packets: u32,
    has_fec_feedback: i32,
}

#[repr(C)]
struct Callbacks {
    video_setup: extern "C" fn(*mut c_void, i32, i32, i32, i32) -> c_int,
    video: extern "C" fn(
        *mut c_void,
        i32,
        i32,
        u32,
        u64,
        u64,
        u16,
        u8,
        i32,
        *const u8,
        usize,
    ) -> c_int,
    audio_setup: extern "C" fn(*mut c_void, i32, i32, i32, i32, i32, *const u8) -> c_int,
    audio: extern "C" fn(*mut c_void, *const u8, usize),
    status: extern "C" fn(*mut c_void, i32, i32, i32),
    cursor: extern "C" fn(*mut c_void, u8, u32, u16, u16, i16, i16, *const u8, usize),
    clipboard: extern "C" fn(*mut c_void, u8, *const u8, usize, u64, u64, u32),
    clipboard_raw: extern "C" fn(*mut c_void, *const u8, usize),
    rumble: extern "C" fn(*mut c_void, u16, u16, u16),
    rumble_triggers: extern "C" fn(*mut c_void, u16, u16, u16),
}

const CALLBACKS: Callbacks = Callbacks {
    video_setup,
    video,
    audio_setup,
    audio,
    status,
    cursor,
    clipboard,
    clipboard_raw,
    rumble: gamepad::rumble,
    rumble_triggers: gamepad::rumble_triggers,
};

unsafe extern "C" {
    fn deskferry_stream_new(callbacks: Callbacks, user: *mut c_void) -> *mut c_void;
    fn deskferry_stream_start(stream: *mut c_void, config: *const NativeConfig) -> i32;
    fn deskferry_stream_stop(stream: *mut c_void);
    fn deskferry_stream_free(stream: *mut c_void);
    fn deskferry_stream_enter_scope(stream: *mut c_void) -> *mut c_void;
    fn deskferry_stream_leave_scope(previous: *mut c_void);
    fn deskferry_stream_mouse_position(
        stream: *mut c_void,
        x: i16,
        y: i16,
        width: i16,
        height: i16,
    ) -> i32;
    fn deskferry_stream_mouse_move(stream: *mut c_void, dx: i16, dy: i16) -> i32;
    fn deskferry_stream_mouse_button(stream: *mut c_void, button: i32, down: i32) -> i32;
    fn deskferry_stream_scroll(stream: *mut c_void, vertical: i16, horizontal: i16) -> i32;
    fn deskferry_stream_key(
        stream: *mut c_void,
        vk: u16,
        down: i32,
        modifiers: u8,
        flags: u8,
    ) -> i32;
    fn deskferry_stream_text(stream: *mut c_void, text: *const c_char, length: u32) -> i32;
    fn deskferry_stream_clipboard_owner(stream: *mut c_void, owner: i32) -> i32;
    fn deskferry_stream_clipboard_item(
        stream: *mut c_void,
        kind: u8,
        data: *const u8,
        length: u32,
    ) -> i32;
    fn deskferry_stream_clipboard_raw(stream: *mut c_void, data: *const u8, length: i32) -> i32;
    fn deskferry_stream_host_features(stream: *mut c_void) -> u32;
    fn deskferry_stream_cursor_mode(stream: *mut c_void, local: i32) -> i32;
    fn deskferry_stream_request_keyframe(stream: *mut c_void);
    fn deskferry_stream_set_bitrate(stream: *mut c_void, kbps: i32) -> i32;
    fn deskferry_stream_set_resolution(stream: *mut c_void, width: i32, height: i32) -> i32;
    fn deskferry_stream_network_stats(stream: *mut c_void) -> NativeNetworkStats;
}

fn with_sink<T>(user: *mut c_void, operation: impl FnOnce(&dyn Sink) -> T) -> Option<T> {
    if user.is_null() {
        return None;
    }
    let sink = unsafe { &*user.cast::<Arc<dyn Sink>>() };
    catch_unwind(AssertUnwindSafe(|| operation(sink.as_ref()))).ok()
}

unsafe fn bytes<'a>(data: *const u8, length: usize) -> &'a [u8] {
    if data.is_null() || length == 0 {
        &[]
    } else {
        unsafe { slice::from_raw_parts(data, length) }
    }
}

extern "C" fn video_setup(
    user: *mut c_void,
    format: i32,
    width: i32,
    height: i32,
    fps: i32,
) -> i32 {
    let config = VideoConfig {
        format,
        width: width as u32,
        height: height as u32,
        fps: fps as u32,
    };
    if with_sink(user, |sink| sink.video_setup(config)) == Some(true) {
        0
    } else {
        -1
    }
}

extern "C" fn video(
    user: *mut c_void,
    number: i32,
    frame_type: i32,
    presentation_ms: u32,
    receive_ms: u64,
    enqueue_ms: u64,
    host_processing_tenths_ms: u16,
    color_space: u8,
    hdr: i32,
    data: *const u8,
    length: usize,
) -> i32 {
    let frame = Frame {
        data: unsafe { bytes(data, length) },
        number: number as u32,
        keyframe: frame_type == 1,
        presentation_ms,
        receive_ms,
        enqueue_ms,
        host_processing_tenths_ms,
        color_space,
        hdr_active: hdr != 0,
    };
    i32::from(with_sink(user, |sink| sink.video(frame)) == Some(true))
}

extern "C" fn audio_setup(
    user: *mut c_void,
    sample_rate: i32,
    channels: i32,
    streams: i32,
    coupled_streams: i32,
    samples_per_frame: i32,
    mapping: *const u8,
) -> i32 {
    if !(1..=16).contains(&channels) {
        return -1;
    }
    let config = AudioConfig {
        sample_rate: sample_rate as u32,
        channels: channels as u8,
        streams: streams as u8,
        coupled_streams: coupled_streams as u8,
        samples_per_frame: samples_per_frame as u32,
        mapping: unsafe { bytes(mapping, channels as usize) }.to_vec(),
    };
    if with_sink(user, |sink| sink.audio_setup(config)) == Some(true) {
        0
    } else {
        -1
    }
}

extern "C" fn audio(user: *mut c_void, data: *const u8, length: usize) {
    with_sink(user, |sink| sink.audio(unsafe { bytes(data, length) }));
}

extern "C" fn status(user: *mut c_void, event: i32, argument: i32, detail: i32) {
    let status = match event {
        1 => Status::StageStarting(argument),
        2 => Status::StageComplete(argument),
        3 => Status::StageFailed {
            stage: argument,
            code: detail,
        },
        4 => Status::Connected,
        5 => Status::Terminated(argument),
        6 => Status::NetworkQuality(argument),
        7 => Status::ResolutionChanged {
            width: argument as u32,
            height: detail as u32,
        },
        _ => return,
    };
    with_sink(user, |sink| sink.status(status));
}

extern "C" fn cursor(
    user: *mut c_void,
    flags: u8,
    shape_id: u32,
    width: u16,
    height: u16,
    hotspot_x: i16,
    hotspot_y: i16,
    data: *const u8,
    length: usize,
) {
    let cursor = Cursor {
        has_shape: flags & 1 != 0,
        visible: flags & 2 != 0,
        shape_id,
        width,
        height,
        hotspot_x,
        hotspot_y,
        bgra: unsafe { bytes(data, length) },
    };
    with_sink(user, |sink| sink.cursor(cursor));
}

extern "C" fn clipboard(
    user: *mut c_void,
    kind: u8,
    data: *const u8,
    length: usize,
    item_id: u64,
    content_hash: u64,
    flags: u32,
) {
    let kind = match kind {
        0 => ClipboardKind::Empty,
        1 => ClipboardKind::Text,
        2 => ClipboardKind::Png,
        _ => return,
    };
    let item = Clipboard {
        kind,
        data: unsafe { bytes(data, length) },
        item_id,
        content_hash,
        snapshot: flags & 1 != 0,
    };
    with_sink(user, |sink| sink.clipboard(item));
}

extern "C" fn clipboard_raw(user: *mut c_void, data: *const u8, length: usize) {
    with_sink(user, |sink| {
        sink.clipboard_raw(unsafe { bytes(data, length) })
    });
}

#[cfg(test)]
mod tests {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };

    use super::*;

    #[test]
    fn automatic_rate_tracks_resolved_size_and_refresh() {
        assert_eq!(automatic_bitrate_mbps(1920, 1080, 60, 1.5, false), 30);
        assert_eq!(automatic_bitrate_mbps(3840, 2160, 60, 1.5, false), 120);
        assert_eq!(automatic_bitrate_mbps(3840, 2160, 150, 1.0, false), 126);
        assert_eq!(automatic_bitrate_mbps(8192, 8192, 480, 1.5, true), 500);
    }

    #[test]
    fn video_rate_needs_two_samples_from_the_same_connection() {
        let stats = NetworkStats {
            video_bytes: 8_500_000,
            video_frame_loss_percent: 0.0,
            control_rtt_ms: None,
            control_rtt_variance_ms: None,
            fec_packet_sample: None,
        };
        let interval = Duration::from_secs(2);
        assert_eq!(stats.video_mbps(Some(1_000_000), interval), Some(30.0));
        assert_eq!(stats.video_mbps(None, interval), None);
        assert_eq!(stats.video_mbps(Some(9_000_000), interval), None);
        assert_eq!(stats.video_mbps(Some(0), Duration::ZERO), None);
    }

    #[derive(Default)]
    struct StatusLog(Mutex<Vec<Status>>);

    impl Sink for StatusLog {
        fn status(&self, event: Status) {
            self.0.lock().unwrap().push(event);
        }
    }

    #[test]
    fn routes_parallel_start_attempts_to_their_own_callbacks() {
        fn rejected_attempt() -> (StreamError, Vec<Status>) {
            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            listener.set_nonblocking(true).unwrap();
            let server = thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(3);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => {
                            panic!("Moonlight did not connect to the local RTSP fixture: {error}")
                        }
                    }
                };
                socket.set_nonblocking(false).unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                socket
                    .set_write_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = [0; 1024];
                assert!(socket.read(&mut request).unwrap() > 0);
                socket
                    .write_all(b"RTSP/1.0 404 Not Found\r\nCSeq: 1\r\nContent-Length: 0\r\n\r\n")
                    .unwrap();
            });
            let events = Arc::new(StatusLog::default());
            let config = Config {
                host: "127.0.0.1".into(),
                app_version: "7.1.431.-1".into(),
                gfe_version: None,
                rtsp_url: format!("rtsp://127.0.0.1:{port}"),
                server_codec_modes: 1,
                width: 1920,
                height: 1080,
                fps: 60,
                bitrate_kbps: 10_000,
                remote_input_key: [0; 16],
                remote_input_iv: [0; 16],
                audio: true,
            };
            let result = Connection::start(config, events.clone());
            server.join().unwrap();
            let result = result.err().expect("the server rejected the RTSP request");
            let events = events.0.lock().unwrap().clone();
            (result, events)
        }

        let second = thread::spawn(rejected_attempt);
        for (result, statuses) in [rejected_attempt(), second.join().unwrap()] {
            assert_eq!(result, StreamError::Start(404));
            assert_eq!(
                statuses
                    .iter()
                    .filter(|&&status| status == Status::StageStarting(4))
                    .count(),
                1
            );
            assert_eq!(
                statuses.last(),
                Some(&Status::StageFailed {
                    stage: 4,
                    code: 404
                })
            );
        }
    }
}
