//! Time batches accepted by the swap chain. The compositor may still
//! drop or repeat pictures before scan-out.
use std::time::{Duration, Instant};

#[derive(Default)]
pub struct PresentationCadence {
    last: Option<Instant>,
    intervals: Vec<Duration>,
    overflow: bool,
}

pub struct PresentationSample {
    pub count: usize,
    pub p95: Duration,
    pub maximum: Duration,
    pub stalls: usize,
}

impl PresentationCadence {
    /// Call once when a submission presented one or more pictures. A
    /// batch of delayed frames must not add spurious zero-length samples.
    pub fn presented(&mut self, now: Instant) {
        if let Some(previous) = self.last.replace(now) {
            if self.intervals.len() == 65_536 {
                self.overflow = true;
            } else {
                self.intervals.push(now.saturating_duration_since(previous));
            }
        }
    }

    /// A hidden or occluded surface cannot establish a visible interval.
    pub fn interrupt(&mut self) {
        self.last = None;
    }

    /// Keep the previous timestamp across reporting boundaries, so a
    /// long stall spanning two windows is counted once, upon recovery.
    /// Reject incomplete statistics if the caller forgot to sample.
    pub fn take_sample(&mut self) -> Option<PresentationSample> {
        if std::mem::take(&mut self.overflow) {
            self.intervals.clear();
            return None;
        }
        self.intervals.sort_unstable();
        let maximum = *self.intervals.last()?;
        let count = self.intervals.len();
        let p95 = self.intervals[(count * 95 - 1) / 100];
        let stalls = count
            - self
                .intervals
                .partition_point(|&t| t < Duration::from_millis(100));
        self.intervals.clear();
        Some(PresentationSample {
            count,
            p95,
            maximum,
            stalls,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalls_survive_reporting_boundaries_but_not_background_time() {
        let mut c = PresentationCadence::default();
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        assert!(c.take_sample().is_none());
        c.presented(at(0));
        c.presented(at(99));
        assert_eq!(c.take_sample().unwrap().stalls, 0);
        assert!(c.take_sample().is_none());
        c.presented(at(199));
        c.interrupt();
        for i in 0..20 {
            c.presented(at(2000 + 16 * i));
        }
        let s = c.take_sample().unwrap();
        assert_eq!((s.count, s.stalls), (20, 1));
        assert_eq!(s.maximum, Duration::from_millis(100));
        assert_eq!(s.p95, Duration::from_millis(16));
    }
}
