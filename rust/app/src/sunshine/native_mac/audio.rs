//! The adapter selects one output for a group of windows. Its lifetime is
//! independent of the video surface, which is replaced on every format change.
use deskferry_stream::macos::Media;
use serde_json::Value;

use std::{
    sync::atomic::{AtomicU8, Ordering},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

// One connection carries one already-mixed application stream. Its gain must
// not jump when a different application becomes the local output. Zero here
// means no output has started yet; each view keeps its own mute and grant.
#[derive(Clone, Default)]
pub(in crate::sunshine) struct AppMix(Arc<AtomicU8>);

impl AppMix {
    pub(in crate::sunshine) fn for_view(view: &crate::sunshine::View) -> Option<Self> {
        let surface = view.input["nativeSurfaceId"].as_str()?;
        if view.input["nativePluginId"] != "terndock.remote"
            || !(surface.starts_with("app:") || surface.starts_with("window:"))
        {
            return None;
        }
        Some(view.adapter_link.as_ref()?.app_mix.clone())
    }

    fn level(&self) -> Option<u8> {
        Some(self.0.load(Ordering::Relaxed)).filter(|v| *v != 0)
    }

    fn start(&self, level: u8) {
        let _ = self
            .0
            .compare_exchange(0, level, Ordering::Relaxed, Ordering::Relaxed);
    }

    pub(in crate::sunshine) fn accept(&self, config: &Value, patch: &Value) {
        // Only an acknowledged slider edit can change other windows' gain.
        // Never let a saved snapshot or resolution change reset the mix.
        let level = volume(true, true, config);
        if level > 0 && patch["volume"].as_u64() == Some(level.into()) {
            self.0.store(level, Ordering::Relaxed);
        }
    }
}

#[derive(Default)]
pub(super) struct Output {
    selected: bool,
    volume: u8,
    sink: Option<Sink>,
    mix: Option<AppMix>,
}

struct Packet {
    at: Instant,
    bytes: Vec<u8>,
    volume: u8,
}

struct Sink {
    tx: mpsc::Sender<Packet>,
    status: Arc<Mutex<(&'static str, Instant)>>,
}

impl Sink {
    fn new() -> Option<Self> {
        // Starting AVAudioEngine can take hundreds of milliseconds. It must
        // never hold the video, keyboard or connection supervisor while a
        // headset reconnects. The worker owns only the sink, never a session.
        let (tx, mut rx) = mpsc::channel::<Packet>(4);
        let status = Arc::new(Mutex::new(("waiting", Instant::now())));
        let report = status.clone();
        std::thread::Builder::new()
            .name("remote-audio".into())
            .spawn(move || {
                if rx.is_closed() {
                    return;
                }
                // Media's decoder and display are lazy. This instance creates
                // only the Opus converter and player, never a video pipeline.
                let Some(sink) = Media::new() else { return };
                sink.setup_audio(480);
                *report.lock().unwrap() = (sink.audio_status(), Instant::now());
                while let Some(packet) = rx.blocking_recv() {
                    // Closing the sender revokes the entire queue. Never drain
                    // old speech on a different view or after a slow device open.
                    if rx.is_closed() {
                        break;
                    }
                    if packet.at.elapsed() >= Duration::from_millis(50) {
                        continue;
                    }
                    sink.audio(&packet.bytes, packet.volume);
                    *report.lock().unwrap() = (sink.audio_status(), Instant::now());
                }
                sink.stop_audio();
            })
            .ok()?;
        Some(Self { tx, status })
    }

    fn status(&self) -> &'static str {
        if self.tx.is_closed() {
            return "unavailable";
        }
        let (status, last) = *self.status.lock().unwrap();
        if matches!(status, "silent" | "playing") && last.elapsed() >= Duration::from_secs(1) {
            "waiting"
        } else {
            status
        }
    }
}

fn volume(selected: bool, visible: bool, config: &Value) -> u8 {
    if !selected || !visible || config["audio"] != true {
        return 0;
    }
    config["volume"].as_u64().unwrap_or(100).min(100) as u8
}

impl Output {
    pub(super) fn new(mix: Option<AppMix>) -> Self {
        Self {
            mix,
            ..Default::default()
        }
    }

    pub(super) fn mix_volume(&self) -> Option<u8> {
        self.mix.as_ref()?.level()
    }

    pub(super) fn select(&mut self, selected: bool, visible: bool, config: &Value) {
        self.selected = selected;
        self.configure(visible, config);
    }

    pub(super) fn configure(&mut self, visible: bool, config: &Value) {
        self.volume = volume(self.selected, visible, config);
        if self.volume == 0 {
            self.sink = None;
        } else if self.sink.as_ref().is_none_or(|s| s.tx.is_closed()) {
            if let Some(mix) = &self.mix {
                mix.start(self.volume);
            }
            self.sink = Sink::new();
        }
    }

    pub(super) fn packet(&self, data: &[u8]) {
        if let Some(sink) = &self.sink
            && let Ok(slot) = sink.tx.try_reserve()
        {
            slot.send(Packet {
                at: Instant::now(),
                bytes: data.to_vec(),
                volume: self.mix_volume().unwrap_or(self.volume),
            });
        }
    }

    pub(super) fn status(&self) -> Option<&'static str> {
        (self.volume != 0).then(|| self.sink.as_ref().map_or("unavailable", Sink::status))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn macos_app_mix_survives_owner_changes_and_ignores_mutes_and_unrelated_edits() {
        let mix = AppMix::default();
        let a = Output::new(Some(mix.clone()));
        let b = Output::new(Some(mix.clone()));
        assert_eq!(a.mix_volume(), None);
        mix.start(85);
        assert_eq!(b.mix_volume(), Some(85));
        mix.accept(&json!({"audio":true,"volume":5}), &json!({"volume":5}));
        assert_eq!(a.mix_volume(), Some(5));
        mix.start(85);
        mix.accept(&json!({"audio":true,"volume":85}), &json!({"fps":60}));
        mix.accept(&json!({"audio":false,"volume":85}), &json!({"volume":85}));
        mix.accept(&json!({"audio":true,"volume":0}), &json!({"volume":0}));
        assert_eq!(b.mix_volume(), Some(5));
        assert_eq!(Output::default().mix_volume(), None);
        assert_eq!(AppMix::default().level(), None);
    }

    #[test]
    fn macos_remote_audio_needs_the_selected_visible_authorized_route() {
        for selected in [false, true] {
            for visible in [false, true] {
                for enabled in [false, true] {
                    for level in [0, 12, 100] {
                        let config = json!({"audio":enabled, "volume":level});
                        let expected = if selected && visible && enabled {
                            level
                        } else {
                            0
                        };
                        assert_eq!(volume(selected, visible, &config), expected);
                    }
                }
            }
        }
        assert_eq!(volume(true, true, &Value::Null), 0);
    }

    #[test]
    #[ignore = "requires a macOS audio output device"]
    fn macos_remote_opus_preserves_playback_across_video_updates() {
        use std::time::{Duration, Instant};
        // 48 kHz stereo, 10 ms silent Opus packets, same size as TD Host.
        const SILENCE: &[u8] = &[0xf4, 0xff, 0xfe];
        let mut output = Output::default();
        let mut config = json!({"audio":true,"volume":1,"width":1920});
        let start = Instant::now();
        output.select(true, true, &config);
        eprintln!(
            "Returned control to video and input in {:?}",
            start.elapsed()
        );
        let wait_for_pcm = |output: &Output| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while output.status() != Some("silent") {
                assert!(
                    Instant::now() < deadline,
                    "output state {:?}",
                    output.status()
                );
                output.packet(SILENCE);
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait_for_pcm(&output);
        eprintln!("First silent PCM observed in {:?}", start.elapsed());
        let first = Instant::now();
        let mut silent = 0;
        for i in 0..200 {
            let due = first + Duration::from_millis(i * 10);
            std::thread::sleep(due.saturating_duration_since(Instant::now()));
            if i > 0 && i % 10 == 0 {
                config["width"] = json!(if i % 20 == 0 { 1920 } else { 1280 });
                output.configure(true, &config);
                // Reopening resets status to "waiting" until the next packet.
                assert_eq!(output.status(), Some("silent"));
            }
            output.packet(SILENCE);
            if output.status() == Some("silent") {
                silent += 1;
            }
        }
        eprintln!("Silent PCM status on {silent} of 200 polls");
        assert!(silent >= 190);
        output.configure(false, &config);
        assert!(output.sink.is_none());
        output.packet(SILENCE);
        assert!(output.status().is_none());
        output.configure(true, &config);
        wait_for_pcm(&output);
        assert_eq!(output.status(), Some("silent"));
        output.configure(true, &json!({"audio":true,"volume":0}));
        assert!(output.sink.is_none());
        output.select(false, true, &config);
        assert!(output.sink.is_none());
    }
}
