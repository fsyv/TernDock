//! Both macOS players report completed video payloads and actual successful
//! decodes separately. Submitting to AppKit is not a presentation receipt.
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Default, Clone, Copy)]
pub struct Frames {
    pub received: u64,
    pub decoded: u64,
    pub decode: Duration,
}

impl Frames {
    // The Moonlight callback keeps cumulative counters for the lifetime of
    // one output. The supervised player already counts one period at a time.
    pub fn since(self, previous: Self) -> Self {
        Self {
            received: self.received - previous.received,
            decoded: self.decoded - previous.decoded,
            decode: self.decode - previous.decode,
        }
    }

    pub fn report(
        self,
        event: &mut Value,
        seconds: f64,
        submitted: u64,
        presented: Option<(f64, u64)>,
    ) {
        event["receivedFps"] = json!(self.received as f64 / seconds);
        event["decodedFps"] = json!(self.decoded as f64 / seconds);
        event["submittedFps"] = json!(submitted as f64 / seconds);
        if self.decoded != 0 {
            event["decodeMs"] = json!(self.decode.as_secs_f64() * 1000.0 / self.decoded as f64);
        }
        if let Some((fps, drops)) = presented {
            event["renderedFps"] = json!(fps);
            event["rendererDrops"] = json!(drops);
        }
    }
}

#[derive(Default, Clone, Copy)]
pub enum Renderer {
    #[default]
    Off,
    Waiting(Option<u64>),
    Baseline([u64; 3]),
}

impl Renderer {
    pub fn reset(&mut self) {
        *self = Self::Off;
    }

    pub fn sample(
        &mut self,
        enabled: bool,
        read: impl FnOnce() -> Option<[u64; 3]>,
    ) -> Option<(f64, u64)> {
        if !enabled {
            self.reset();
            return None;
        }
        // Each read requests an asynchronous update and returns the last
        // completed one. After a restore the first result can predate the
        // interruption. Discard it, even if repeated while AppKit is busy.
        let current = read();
        if matches!(self, Self::Off) {
            *self = Self::Waiting(current.map(|s| s[0]));
            return None;
        }
        let sample = current?;
        match *self {
            Self::Waiting(Some(old)) if sample[0] <= old => return None,
            Self::Baseline(old) if sample[0] <= old[0] => return None,
            _ => {}
        }
        let Self::Baseline(previous) = std::mem::replace(self, Self::Baseline(sample)) else {
            return None;
        };
        presentation(previous, sample)
    }
}

fn presentation(previous: [u64; 3], current: [u64; 3]) -> Option<(f64, u64)> {
    let [time, total, drops] = current;
    let [then, old_total, old_drops] = previous;
    let us = time.checked_sub(then)?;
    if !(250_000..=3_000_000).contains(&us) {
        return None;
    }
    let dropped = drops.checked_sub(old_drops)?;
    let presented = total.checked_sub(old_total)?.checked_sub(dropped)?;
    Some((presented as f64 * 1_000_000.0 / us as f64, dropped))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_counts_presentation_only_across_fresh_comparable_samples() {
        let a = [1_000_000, 100, 2];
        assert_eq!(presentation(a, [2_000_000, 160, 4]), Some((58., 2)));
        assert_eq!(presentation(a, a), None);
        assert_eq!(presentation(a, [2_000_000, 12, 0]), None);
        assert_eq!(presentation(a, [2_000_000, 101, 5]), None);
        assert_eq!(presentation(a, [7_000_000, 220, 4]), None);
    }

    #[test]
    fn macos_skips_cached_metrics_on_restore_and_waits_for_two_new_samples() {
        let mut meter = Renderer::default();
        let old = [1_000_000, 100, 2];
        assert_eq!(meter.sample(true, || None), None);
        assert_eq!(meter.sample(true, || Some(old)), None);
        assert_eq!(
            meter.sample(false, || panic!("hidden renderer queried")),
            None
        );
        assert_eq!(meter.sample(true, || Some(old)), None);
        assert_eq!(meter.sample(true, || Some(old)), None);
        let fresh = [2_000_000, 120, 2];
        assert_eq!(meter.sample(true, || Some(fresh)), None);
        assert_eq!(meter.sample(true, || Some(fresh)), None);
        assert_eq!(
            meter.sample(true, || Some([3_000_000, 150, 3])),
            Some((29., 1))
        );
        meter.reset();
        assert_eq!(meter.sample(true, || Some([4_000_000, 180, 3])), None);
        assert_eq!(meter.sample(true, || Some([5_000_000, 210, 3])), None);
        assert_eq!(
            meter.sample(true, || Some([6_000_000, 210, 3])),
            Some((0., 0))
        );
    }
}
