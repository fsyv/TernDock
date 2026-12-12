use crate::settings::{CodecPreference, Profile};
use deskferry_stream::{VIDEO_AV1, VIDEO_H264, VIDEO_HEVC};
use deskferry_sunshine::DynamicRange;

const HEVC_FAMILY: i32 = 0x0f00;
const AV1_FAMILY: i32 = 0xf000;
const H264_444: i32 = 0x0004;
const HEVC_MAIN10: i32 = 0x0200;
const AV1_MAIN10: i32 = 0x2000;
const HEVC_444: i32 = 0x0400;
const AV1_444: i32 = 0x4000;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Capability {
    pub sdr: i32,
    pub chroma_444: i32,
    pub hdr10: i32,
}

impl Capability {
    pub fn with_host_limits(mut self, modes: u32) -> Self {
        // ServerCodecModeSupport and VIDEO_FORMAT_* use different bits for AV1 and 4:4:4.
        if modes & 0x00000200 == 0 {
            self.hdr10 &= !HEVC_MAIN10;
        }
        if modes & 0x00020000 == 0 {
            self.hdr10 &= !AV1_MAIN10;
        }
        if modes & 0x00040000 == 0 {
            self.chroma_444 &= !H264_444;
        }
        if modes & 0x00080000 == 0 {
            self.chroma_444 &= !HEVC_444;
        }
        if modes & 0x00200000 == 0 {
            self.chroma_444 &= !AV1_444;
        }
        self
    }
}

pub fn choose(profile: &Profile, target: Capability) -> (i32, DynamicRange) {
    let acceptable = match profile.codec {
        CodecPreference::H264 => VIDEO_H264 | H264_444,
        CodecPreference::Hevc => VIDEO_H264 | H264_444 | HEVC_FAMILY,
        CodecPreference::Av1 => VIDEO_H264 | H264_444 | AV1_FAMILY,
        CodecPreference::Automatic => VIDEO_H264 | H264_444 | HEVC_FAMILY | AV1_FAMILY,
    };
    let sdr = (target.sdr & (VIDEO_H264 | VIDEO_HEVC | VIDEO_AV1) & acceptable) | VIDEO_H264;
    let hdr = target.hdr10 & acceptable;
    let hdr_requested = profile.hdr10 && profile.codec != CodecPreference::H264;
    if hdr_requested && hdr != 0 {
        let mut fallback_families = VIDEO_H264;
        if hdr & HEVC_MAIN10 != 0 {
            fallback_families |= VIDEO_HEVC;
        }
        if hdr & AV1_MAIN10 != 0 {
            fallback_families |= VIDEO_AV1;
        }
        return (hdr | (sdr & fallback_families), DynamicRange::Hdr10);
    }

    let chroma = target.chroma_444 & acceptable;
    let eligible = profile.width.max(profile.height) <= 1920
        && profile.width.min(profile.height) <= 1080
        && profile.fps <= 60;
    if profile.chroma_444 && !hdr_requested && eligible && chroma != 0 {
        return (chroma | sdr, DynamicRange::Sdr);
    }
    (sdr, DynamicRange::Sdr)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: Capability = Capability {
        sdr: VIDEO_H264 | VIDEO_HEVC | VIDEO_AV1,
        chroma_444: H264_444 | HEVC_444 | AV1_444,
        hdr10: 0x0200 | 0x2000,
    };

    #[test]
    fn takes_hdr_only_when_supported_by_the_selected_codec_and_current_display() {
        let mut profile = Profile {
            codec: CodecPreference::Hevc,
            hdr10: true,
            ..Default::default()
        };
        assert_eq!(choose(&profile, CAPS), (0x0301, DynamicRange::Hdr10));
        assert_eq!(
            choose(&profile, Capability { hdr10: 0, ..CAPS }),
            (VIDEO_H264 | VIDEO_HEVC, DynamicRange::Sdr),
        );
        profile.codec = CodecPreference::H264;
        assert_eq!(choose(&profile, CAPS), (VIDEO_H264, DynamicRange::Sdr));
    }

    #[test]
    fn only_adds_full_chroma_within_the_software_decode_profile() {
        let mut profile = Profile {
            codec: CodecPreference::Automatic,
            chroma_444: true,
            ..Default::default()
        };
        assert_eq!(choose(&profile, CAPS), (0x5505, DynamicRange::Sdr));
        (profile.width, profile.height) = (1080, 1920);
        assert_eq!(choose(&profile, CAPS), (0x5505, DynamicRange::Sdr));
        profile.fps = 144;
        assert_eq!(choose(&profile, CAPS), (0x1101, DynamicRange::Sdr));
    }

    #[test]
    fn excludes_unsupported_host_modes_and_avoids_sdr_av1_preempting_hdr_hevc() {
        let profile = Profile {
            codec: CodecPreference::Automatic,
            hdr10: true,
            ..Default::default()
        };
        assert_eq!(
            choose(&profile, CAPS.with_host_limits(0x00000200)),
            (0x0301, DynamicRange::Hdr10)
        );
        assert_eq!(CAPS.with_host_limits(0x00080000).chroma_444, HEVC_444);
    }
}
