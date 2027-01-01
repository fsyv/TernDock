//! Protocol-independent resources for a desktop session. The embedding host
//! owns the window, focus, permissions and teardown. No network is opened.
#[cfg(all(windows, feature = "audio"))]
pub mod audio;
#[cfg(all(windows, feature = "gamepad"))]
pub mod gamepad;
#[cfg(feature = "input")]
pub mod input;
#[cfg(all(any(windows, target_os = "macos"), feature = "microphone"))]
pub mod microphone;
#[cfg(all(windows, feature = "video"))]
pub mod video;

/// Mono Opus capture profile shared with compatible transport adapters.
pub const MIC_SAMPLE_RATE: u32 = 48_000;
pub const MIC_CHANNELS: u16 = 1;
pub const MIC_FRAME_SAMPLES: usize = 960;
pub const MIC_BITRATE: u32 = 64_000;
pub const MIC_OPUS_MAX_BYTES: usize = 1275;

pub const VIDEO_H264: i32 = 0x0001;
pub const VIDEO_HEVC: i32 = 0x0100;
pub const VIDEO_AV1: i32 = 0x1000;

/// Calculate after resolving "follow screen" and refresh rate. Keep the
/// host editor preview in domain/sunshine.ts in sync.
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

/// Standard XInput state. Axes preserve the full signed XInput range, including
/// positive upward Y. Triggers are unsigned values between 0 and 255.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct GamepadState {
    pub buttons: u16,
    pub left_trigger: u8,
    pub right_trigger: u8,
    pub left_x: i16,
    pub left_y: i16,
    pub right_x: i16,
    pub right_y: i16,
}

/// Motor speeds persist until the host changes them or both are set to zero.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Rumble {
    pub slot: u8,
    pub low_frequency: u16,
    pub high_frequency: u16,
}

/// Host request intended for clients with explicit trigger-motor support.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TriggerRumble {
    pub slot: u8,
    pub left: u16,
    pub right: u16,
}

pub const GAMEPAD_SLOTS: usize = 4;

/// A successful send acknowledges the current state. None disconnects a slot.
/// A neutral state releases buttons without unplugging the gamepad.
pub trait GamepadSink {
    type Error;
    fn send(&mut self, slot: u8, state: Option<GamepadState>) -> Result<(), Self::Error>;
}
