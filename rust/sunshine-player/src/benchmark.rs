//! Optional per-second comparison data. The player IPC and recovery log
//! never receive file paths, samples or frame data from this collector.
use super::Metrics;
use deskferry_stream::NetworkStats;
use serde_json::{Value, json};
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, Instant};
use terndock_desktop_media::video::PresentationCounts;

pub(super) struct Collector {
    file: File,
    remaining: u32,
}

impl Collector {
    pub(super) fn from_env() -> Option<Self> {
        Self::open("TERNDOCK_SUNSHINE_BENCHMARK_DIR", "sunshine")
    }

    pub(super) fn native() -> Option<Self> {
        Self::open("TERNDOCK_NATIVE_DESKTOP_BENCHMARK_DIR", "native")
    }

    fn open(variable: &str, prefix: &str) -> Option<Self> {
        let dir = PathBuf::from(std::env::var_os(variable)?);
        if !dir.is_absolute() || !dir.is_dir() {
            return None;
        }
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join(format!("{prefix}-{}.jsonl", std::process::id())))
            .ok()?;
        Some(Self {
            file,
            remaining: 3600,
        })
    }

    pub(super) fn append(&mut self, sample: Value) -> bool {
        self.remaining -= 1;
        writeln!(self.file, "{sample}").is_ok() && self.remaining > 0
    }
}

impl Metrics {
    pub(super) fn record_decode(&mut self, count: u32, elapsed: Duration, collect: bool) {
        self.frames = self.frames.saturating_add(count);
        self.render_time += elapsed;
        if collect && count != 0 {
            // A submission may release multiple buffered frames. Record the
            // amortized CPU time, including conversion and Present, per frame.
            let n = (count as usize).min(2048 - self.submit_times.len());
            self.submit_times
                .extend(std::iter::repeat_n(elapsed / count, n));
        }
    }

    // Only called for visible batches. An occluded or zero-area surface may
    // still produce decoded pictures for snapshots without displaying them.
    pub(super) fn record_present(
        &mut self,
        before: PresentationCounts,
        after: PresentationCounts,
        collect: bool,
    ) {
        let presented = after.presented().saturating_sub(before.presented());
        self.displayed += presented;
        if collect {
            if before.occluded != after.occluded {
                self.cadence.interrupt();
            }
            if presented > 0 {
                self.cadence.presented(Instant::now());
            }
        }
    }

    pub(super) fn sample(
        &mut self,
        elapsed: Duration,
        received: u64,
        dropped: u64,
        network: Option<NetworkStats>,
        (width, height): (u32, u32),
        hardware: bool,
    ) -> Value {
        self.submit_times.sort_unstable();
        let intervals = self.cadence.take_sample();
        let percentile = |pct: usize| {
            let rank = (self.submit_times.len() * pct).div_ceil(100);
            self.submit_times
                .get(rank.saturating_sub(1))
                .map(|t| t.as_secs_f64() * 1000.0)
        };
        json!({
            "elapsedMs": elapsed.as_secs_f64() * 1000.0,
            "width": width, "height": height, "hardware": u8::from(hardware),
            "received": received.saturating_sub(self.received_at_sample_start),
            "decoded": self.frames, "displayed": self.displayed,
            "displayedFps": self.displayed as f64 / elapsed.as_secs_f64(),
            "presentIntervals": intervals.as_ref().map(|s| s.count),
            "presentP95Ms": intervals.as_ref().map(|s| s.p95.as_secs_f64() * 1000.0),
            "presentMaxMs": intervals.as_ref().map(|s| s.maximum.as_secs_f64() * 1000.0),
            "presentStalls100Ms": intervals.as_ref().map(|s| s.stalls),
            "skipped": u64::from(self.frames).saturating_sub(self.displayed),
            "droppedBeforeDecode": dropped.saturating_sub(self.dropped_at_sample_start),
            "decodeP50Ms": percentile(50), "decodeP95Ms": percentile(95),
            "rttMs": network.and_then(|n| n.control_rtt_ms),
            "videoMbps": network.and_then(|n| n.video_mbps(self.previous_bytes, elapsed)),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displayed_excludes_hidden_occluded_and_zero_size_frames() {
        let mut stats = Metrics {
            received_at_sample_start: 10,
            dropped_at_sample_start: 2,
            ..Metrics::default()
        };
        // Hidden batch: decoding continues but presentation is excluded.
        stats.record_decode(1, Duration::from_millis(5), true);
        stats.record_decode(4, Duration::from_millis(4), true);
        stats.record_present(
            PresentationCounts {
                decoded: 100,
                direct_gpu: 90,
                ..Default::default()
            },
            PresentationCounts {
                decoded: 104,
                direct_gpu: 91,
                cpu_converted: 1,
                occluded: 1,
                ..Default::default()
            },
            true,
        );
        let sample = stats.sample(Duration::from_secs(2), 16, 3, None, (1920, 1080), true);
        assert_eq!(sample["received"], 6);
        assert_eq!(sample["decoded"], 5);
        assert_eq!(sample["displayed"], 2);
        assert_eq!(sample["displayedFps"], 1.0);
        assert_eq!(sample["skipped"], 3);
        assert_eq!(sample["droppedBeforeDecode"], 1);
        assert_eq!(sample["decodeP50Ms"], 1.0);
        assert_eq!(sample["decodeP95Ms"], 5.0);
        assert!(sample["presentP95Ms"].is_null());
        assert!(
            sample
                .as_object()
                .unwrap()
                .values()
                .all(|v| v.is_number() || v.is_null())
        );
    }

    #[test]
    fn both_players_report_one_interval_per_presenting_submission() {
        let mut stats = Metrics::default();
        let at = |count| PresentationCounts {
            direct_gpu: count,
            ..Default::default()
        };
        stats.record_present(at(1), at(3), true);
        stats.record_present(at(3), at(3), true);
        stats.record_present(at(3), at(4), true);
        let sample = stats.sample(Duration::from_secs(1), 4, 0, None, (1920, 1080), true);
        assert_eq!(sample["displayed"], 3);
        assert_eq!(sample["presentIntervals"], 1);
        assert_eq!(sample["presentP95Ms"], sample["presentMaxMs"]);
        assert!(sample["presentStalls100Ms"].is_number());
        stats.record_present(
            at(4),
            PresentationCounts {
                occluded: 1,
                ..at(4)
            },
            true,
        );
        stats.record_present(at(4), at(5), true);
        let sample = stats.sample(Duration::from_secs(1), 5, 0, None, (1920, 1080), true);
        assert!(sample["presentMaxMs"].is_null());
    }

    #[test]
    fn disabled_collection_has_no_allocations_and_absent_timings_are_unknown() {
        let mut stats = Metrics::default();
        stats.record_decode(1, Duration::from_millis(1), false);
        assert_eq!(stats.submit_times.capacity(), 0);
        let sample = stats.sample(Duration::from_secs(1), 1, 0, None, (1280, 720), false);
        assert!(sample["decodeP95Ms"].is_null());
        assert_eq!(sample["displayedFps"], 0.0);
    }
}
