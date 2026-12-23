// Once per stats interval. Expensive GPU readback is rare on moving
// pictures. A dark scene may legitimately be black: never cancel on a timer.
#[derive(Default)]
pub struct BlackWatch {
    samples: u8,
    skip: u8,
    wake_pending: bool,
    wake_requested: bool,
}

impl BlackWatch {
    pub fn confirmed(&self) -> bool {
        self.samples >= 6
    }

    // The first IDR can arrive while the Windows console is still asleep.
    // Ask again after real user input, once per blackout, on the next tick.
    pub fn note_input(&mut self) {
        if self.confirmed() && !self.wake_requested {
            self.wake_pending = true;
        }
    }

    pub fn sample(&mut self, moving: bool, probe: impl FnOnce() -> bool) -> bool {
        if self.skip > 0 {
            self.skip -= 1;
            return false;
        }
        if !probe() {
            *self = Self::default();
            self.skip = if moving { 11 } else { 2 };
            return false;
        }
        self.samples = self.samples.saturating_add(1);
        if std::mem::take(&mut self.wake_pending) {
            self.wake_requested = true;
            return true;
        }
        self.samples == 2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wake_requests_one_more_keyframe_only_if_the_picture_is_still_black() {
        let mut watch = BlackWatch::default();
        for restored in [false, true] {
            for _ in 0..20 {
                watch.sample(false, || true);
            }
            watch.note_input();
            assert_eq!(watch.sample(false, || !restored), !restored);
            for _ in 0..20 {
                watch.note_input();
                assert!(!watch.sample(false, || !restored));
            }
            watch.sample(false, || false);
            assert!(!watch.confirmed());
        }
    }

    #[test]
    fn black_video_requests_one_keyframe_then_offers_repair_only_while_black() {
        let mut watch = BlackWatch::default();
        let mut requests = 0;
        for i in 1..=15 {
            requests += usize::from(watch.sample(false, || true));
            assert_eq!(watch.confirmed(), i >= 6);
        }
        assert_eq!(requests, 1);
        watch.sample(true, || false);
        assert!(!watch.confirmed());
        for _ in 0..11 {
            assert!(!watch.sample(true, || panic!("unexpected readback")));
        }
        for _ in 0..2 {
            watch.sample(false, || true);
        }
        watch.sample(false, || false);
        assert!(!watch.confirmed());
    }
}
