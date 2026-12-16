//! AVAudioEngine may stop on a route change. Retry from the serialized
//! audio callback without restarting the video or replaying queued packets.
use std::time::{Duration, Instant};

#[derive(Default)]
pub(super) struct Playback {
    samples: u32,
    retry: Option<Instant>,
    decode_errors: u8,
    last_pcm: Option<Instant>,
    last_signal: Option<Instant>,
}

impl Playback {
    pub fn start(&mut self, samples: u32, now: Instant, open: impl FnOnce(u32) -> bool) -> bool {
        *self = Self::default();
        if !matches!(samples, 120 | 240 | 480 | 960) {
            return false;
        }
        self.samples = samples;
        if open(samples) {
            return true;
        }
        self.retry = Some(now + Duration::from_secs(1));
        false
    }

    pub fn submit(
        &mut self,
        now: Instant,
        open: impl FnOnce(u32) -> bool,
        play: impl FnOnce() -> i32,
    ) -> bool {
        if self.samples == 0 {
            return false;
        }
        if let Some(deadline) = self.retry {
            if now < deadline {
                return false;
            }
            if !self.start(self.samples, now, open) {
                return false;
            }
        }
        // Keep in sync with td_media_audio in native/macos.m.
        match play() {
            -1 => {
                self.retry = Some(now + Duration::from_secs(1));
                self.decode_errors = 0;
                return false;
            }
            0 => {
                self.decode_errors += 1;
                if self.decode_errors >= 3 {
                    self.retry = Some(now + Duration::from_secs(1));
                }
                return false;
            }
            2 => self.last_pcm = Some(now),
            3 => {
                self.last_signal = Some(now);
                self.last_pcm = Some(now);
            }
            _ => {} // converter buffering or queue already full
        }
        self.decode_errors = 0;
        true
    }

    pub fn status(&self, now: Instant) -> &'static str {
        let recent = |time: Option<Instant>| {
            time.is_some_and(|t| now.saturating_duration_since(t) < Duration::from_secs(1))
        };
        if self.samples == 0 || self.decode_errors >= 3 {
            "decodeError"
        } else if self.retry.is_some() {
            "unavailable"
        } else if recent(self.last_signal) {
            "playing"
        } else if recent(self.last_pcm) {
            "silent"
        } else {
            "waiting"
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn device_loss_reopens_once_and_distinguishes_silence_from_no_packets() {
        let mut audio = Playback::default();
        let mut now = Instant::now();
        assert!(!audio.start(240, now, |_| false));
        for _ in 0..100 {
            assert!(!audio.submit(now, |_| panic!(), || panic!()));
        }
        assert_eq!(audio.status(now), "unavailable");
        now += Duration::from_secs(1);
        assert!(audio.submit(now, |n| n == 240, || 2));
        assert_eq!(audio.status(now), "silent");
        assert!(audio.submit(now, |_| panic!(), || 3));
        assert_eq!(audio.status(now), "playing");
        assert!(!audio.submit(now, |_| panic!(), || -1));
        assert_eq!(audio.status(now), "unavailable");
        now += Duration::from_secs(1);
        assert!(audio.submit(now, |_| true, || 3));
        assert_eq!(audio.status(now), "playing");
        assert_eq!(audio.status(now + Duration::from_secs(2)), "waiting");
    }
    #[test]
    fn a_bad_packet_does_not_disable_playback() {
        let mut audio = Playback::default();
        let now = Instant::now();
        assert!(audio.start(960, now, |_| true));
        assert!(!audio.submit(now, |_| panic!(), || 0));
        assert!(audio.submit(now, |_| panic!(), || 3));
        for _ in 0..3 {
            assert!(!audio.submit(now, |_| panic!(), || 0));
        }
        assert_eq!(audio.status(now), "decodeError");
        assert!(audio.submit(now + Duration::from_secs(1), |n| n == 960, || 3));
        assert_eq!(audio.status(now + Duration::from_secs(1)), "playing");
    }
}
