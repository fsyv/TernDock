//! A native child does not receive WM_MOVE when its top-level Tauri window
//! moves. Sample its actual monitor after placement and while playing, never
//! deriving a resolution from the window's (possibly scaled) desktop bounds.
use super::*;
#[path = "../../windows-monitor.rs"]
mod system;
pub(super) use system::Monitor;

impl Monitor {
    pub fn read(window: &Window, follow_refresh: bool) -> Option<Self> {
        let RawWindowHandle::Win32(raw) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        Self::from_window(raw.hwnd.get(), follow_refresh)
    }
}

pub(super) struct MonitorWatch {
    accepted: Option<Monitor>,
    candidate: Option<Monitor>,
    next: Instant,
}

impl MonitorWatch {
    pub fn new(accepted: Option<Monitor>) -> Self {
        Self {
            accepted,
            candidate: None,
            next: Instant::now(),
        }
    }

    pub fn poll(&mut self, now: Instant, window: &Window, follow_refresh: bool) -> Option<Monitor> {
        if now < self.next {
            return None;
        }
        self.next = now + Duration::from_millis(500);
        self.observe(Monitor::read(window, follow_refresh))
    }

    // Commit once per stable change. Ignore intermediate monitor crossings
    // during a drag and refresh-rate gaps while Windows switches display mode.
    fn observe(&mut self, next: Option<Monitor>) -> Option<Monitor> {
        if self.accepted == next
            || next.is_none()
            || (self.accepted.is_some_and(|m| m.refresh.is_some())
                && next.is_some_and(|m| m.refresh.is_none()))
        {
            self.candidate = None;
        } else if self.candidate == next {
            self.accepted = next;
            self.candidate = None;
            return next;
        } else {
            self.candidate = next;
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settling_on_another_monitor_requests_exactly_one_change() {
        let first = Monitor {
            handle: 1,
            size: (1920, 1080),
            refresh: Some(60),
        };
        let second = Monitor {
            handle: 2,
            size: (3840, 2160),
            refresh: Some(120),
        };
        let mut watch = MonitorWatch::new(Some(first));
        for state in [Some(second), None, Some(first), Some(second)] {
            assert_eq!(watch.observe(state), None);
        }
        assert_eq!(watch.observe(Some(second)), Some(second));
        for _ in 0..8 {
            assert_eq!(watch.observe(Some(second)), None);
        }
        let gap = Monitor {
            refresh: None,
            ..second
        };
        assert_eq!(watch.observe(Some(gap)), None);
        assert_eq!(watch.observe(Some(gap)), None);
        let updated = Monitor {
            refresh: Some(144),
            ..second
        };
        assert_eq!(watch.observe(Some(updated)), None);
        assert_eq!(watch.observe(Some(updated)), Some(updated));
        assert_eq!(watch.observe(Some(updated)), None);
    }
}
