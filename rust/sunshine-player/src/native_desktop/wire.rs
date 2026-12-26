//! TD owns the trusted control channel. This parser accepts media and
//! local rendering controls only, never a server address or credentials.
use super::super::Scaling;
use serde::Deserialize;
use std::io::{self, Read};
use terndock_desktop_media::{VIDEO_AV1, VIDEO_H264, VIDEO_HEVC};

const VIDEO_LIMIT: usize = 8 * 1024 * 1024;
const JSON_LIMIT: usize = 64 * 1024;
const OPUS_LIMIT: usize = 1275;
const FRAME_HEADER: usize = 9;

#[derive(Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(super) enum Codec {
    H264,
    Hevc,
    Av1,
}

impl Codec {
    pub fn format(self, hdr: bool, chroma444: bool) -> u32 {
        match (self, hdr, chroma444) {
            (Self::H264, _, false) => VIDEO_H264 as u32,
            (Self::H264, _, true) => 0x0004,
            (Self::Hevc, false, false) => VIDEO_HEVC as u32,
            (Self::Hevc, true, _) => 0x0200,
            (Self::Hevc, false, true) => 0x0400,
            (Self::Av1, false, false) => VIDEO_AV1 as u32,
            (Self::Av1, true, _) => 0x2000,
            (Self::Av1, false, true) => 0x4000,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
            Self::Av1 => "AV1",
        }
    }
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub(super) struct Controls {
    pub scaling: Scaling,
    pub view_only: bool,
    pub lock_mouse: bool,
    pub game_mode: bool,
    pub game_window: bool,
    pub gamepad: bool,
    pub rumble: bool,
    pub remote_keys: bool,
    pub mcp: bool,
    pub volume: u8,
    pub audio: bool,
    pub hardware: bool,
}

impl Default for Controls {
    fn default() -> Self {
        Self {
            scaling: Scaling::Fit,
            view_only: true,
            lock_mouse: false,
            game_mode: false,
            game_window: false,
            gamepad: false,
            rumble: false,
            remote_keys: false,
            mcp: false,
            volume: 100,
            audio: true,
            hardware: true,
        }
    }
}

impl Controls {
    pub(super) fn local_ime(&self) -> bool {
        !(self.game_window || self.game_mode || self.lock_mouse)
    }
}

#[derive(Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub(super) enum Command {
    Video {
        codec: Codec,
        #[serde(default)]
        hdr: bool,
        #[serde(default)]
        chroma444: bool,
        width: u32,
        height: u32,
        fps: u32,
    },
    Audio {
        enabled: bool,
        #[serde(default = "stereo")]
        channels: u8,
    },
    Rumble {
        slot: u8,
        low: u16,
        high: u16,
    },
    Configure {
        config: Controls,
        request_id: Option<String>,
    },
    Focus {
        active: bool,
        visible: Option<bool>,
    },
    DesktopRequest(super::super::desktop::Request),
    Screenshot,
    Preempt,
    Release,
    Stop,
}

fn stereo() -> u8 { 2 }

pub(super) fn annex_b(bytes: &[u8]) -> bool {
    matches!(bytes, [0, 0, 1, _, ..] | [0, 0, 0, 1, _, ..])
}

pub(super) fn obu(bytes: &[u8]) -> bool {
    // Low-overhead AV1 OBU: forbidden and reserved bits clear; size field present.
    bytes.len() >= 2 && bytes[0] & 0x83 == 2 && bytes[0] & 0x78 != 0
}

pub(super) enum Packet {
    Control(Command),
    Video {
        key: bool,
        number: u32,
        pts_ms: u32,
        bytes: Vec<u8>,
    },
    Audio(Vec<u8>),
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

pub(super) fn read(reader: &mut impl Read) -> io::Result<Packet> {
    let mut header = [0; 5];
    reader.read_exact(&mut header)?;
    let len = (u32::from_be_bytes(header[..4].try_into().unwrap()) as usize)
        .checked_sub(1)
        .ok_or_else(invalid)?;
    let mut read_bytes = |n| {
        let mut data = vec![0; n];
        reader.read_exact(&mut data)?;
        Ok::<_, io::Error>(data)
    };
    match header[4] {
        0 if (1..=JSON_LIMIT).contains(&len) => {
            let command: Command =
                serde_json::from_slice(&read_bytes(len)?).map_err(|_| invalid())?;
            let valid = match &command {
                Command::Video {
                    width, height, fps, codec, hdr, chroma444
                } => {
                    (2..=8192).contains(width)
                        && (2..=8192).contains(height)
                        && width.is_multiple_of(2)
                        && height.is_multiple_of(2)
                        && !(*hdr && (*chroma444 || *codec == Codec::H264))
                        && (1..=480).contains(fps)
                }
                Command::Audio { channels, .. } => matches!(*channels, 2 | 6 | 8),
                Command::Configure { config, request_id } => {
                    config.volume <= 100 && request_id.as_ref().is_none_or(|id| id.len() <= 256)
                }
                _ => true,
            };
            valid
                .then_some(Packet::Control(command))
                .ok_or_else(invalid)
        }
        1 if (FRAME_HEADER + 4..=FRAME_HEADER + VIDEO_LIMIT).contains(&len) => {
            let mut frame = [0; FRAME_HEADER];
            reader.read_exact(&mut frame)?;
            if frame[0] > 1 {
                return Err(invalid());
            }
            let mut bytes = vec![0; len - FRAME_HEADER];
            reader.read_exact(&mut bytes)?;
            if !annex_b(&bytes) && !obu(&bytes) {
                return Err(invalid());
            }
            Ok(Packet::Video {
                key: frame[0] == 1,
                number: u32::from_be_bytes(frame[1..5].try_into().unwrap()),
                pts_ms: u32::from_be_bytes(frame[5..9].try_into().unwrap()),
                bytes,
            })
        }
        2 if (1..=OPUS_LIMIT).contains(&len) => Ok(Packet::Audio(read_bytes(len)?)),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(tag: u8, bytes: &[u8]) -> io::Result<Packet> {
        let mut wire = ((bytes.len() + 1) as u32).to_be_bytes().to_vec();
        wire.push(tag);
        wire.extend_from_slice(bytes);
        read(&mut wire.as_slice())
    }

    #[test]
    fn rejects_untrusted_lengths_before_allocation() {
        for (tag, len) in [(0, 0u32), (0, 65538), (1, u32::MAX), (2, 1277), (3, 5)] {
            let mut header = len.to_be_bytes().to_vec();
            header.push(tag);
            assert_eq!(
                read(&mut header.as_slice()).err().unwrap().kind(),
                io::ErrorKind::InvalidData
            );
        }
        assert!(packet(1, &[0; 13]).is_err());
        assert!(packet(1, &[2, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 1, 5]).is_err());
    }

    #[test]
    fn media_profiles_are_explicit_and_legacy_audio_stays_stereo() {
        assert_eq!(Codec::Hevc.format(true,false), 0x0200);
        assert_eq!(Codec::Av1.format(false,true), 0x4000);
        assert!(obu(&[0x12,0,0x0a,0]));
        assert!(!obu(&[0,0,0,1,5]));
        assert!(matches!(packet(0, br#"{"type":"audio","enabled":true}"#).unwrap(),
            Packet::Control(Command::Audio {channels:2,..})));
        assert!(packet(0, br#"{"type":"audio","enabled":true,"channels":3}"#).is_err());
        assert!(packet(0, br#"{"type":"video","codec":"hevc","hdr":true,"chroma444":true,"width":640,"height":480,"fps":60}"#).is_err());
    }

    #[test]
    fn big_endian_frame_and_safe_configuration_defaults() {
        let frame = [1, 0, 0, 1, 2, 0, 0, 3, 4, 0, 0, 0, 1, 0x65];
        let Packet::Video {
            key,
            number,
            pts_ms,
            bytes,
        } = packet(1, &frame).unwrap()
        else {
            panic!()
        };
        assert!(key);
        assert_eq!((number, pts_ms), (258, 772));
        assert_eq!(bytes, &frame[9..]);
        let Packet::Control(Command::Configure { config, .. }) =
            packet(0, br#"{"type":"configure","config":{"remoteKeys":true}}"#).unwrap()
        else {
            panic!()
        };
        assert!(config.view_only && config.remote_keys);
        assert!(!config.gamepad && !config.rumble);
        assert!(matches!(
            packet(0, br#"{"type":"rumble","slot":2,"low":256,"high":65535}"#).unwrap(),
            Packet::Control(Command::Rumble {
                slot: 2,
                low: 256,
                high: 65535
            })
        ));
        assert!(packet(0, br#"{"type":"rumble","slot":0,"low":65536,"high":1}"#).is_err());
        assert!(packet(0, br#"{"type":"start","address":"127.0.0.1"}"#).is_err());
        assert!(
            packet(
                0,
                br#"{"type":"video","codec":"h264","width":1920,"height":1080,"fps":0}"#
            )
            .is_err()
        );
    }
}
