//! A native child does not receive WM_MOVE when its top-level Tauri window
//! moves. Sample its actual monitor after placement and while playing, never
//! deriving a resolution from the window's (possibly scaled) desktop bounds.
use super::*;
use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct Monitor {
    pub handle: usize,
    pub size: (u32, u32),
    pub refresh: Option<u32>,
}

impl Monitor {
    pub fn read(window: &Window, follow_refresh: bool) -> Option<Self> {
        let RawWindowHandle::Win32(raw) = window.window_handle().ok()?.as_raw() else {
            return None;
        };
        // Read a single monitor snapshot. Removal during a display settings
        // change can invalidate the handle between queries; retry on next tick.
        unsafe {
            let handle = MonitorFromWindow(raw.hwnd.get() as *mut _, MONITOR_DEFAULTTONEAREST);
            let mut info = MONITORINFOEXW::default();
            info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
            if GetMonitorInfoW(handle, &mut info.monitorInfo) == 0 {
                return None;
            }
            let rect = info.monitorInfo.rcMonitor;
            let width = u32::try_from(rect.right - rect.left).ok()?;
            let height = u32::try_from(rect.bottom - rect.top).ok()?;
            if width == 0 || height == 0 {
                return None;
            }
            let mut mode = DEVMODEW {
                dmSize: size_of::<DEVMODEW>() as u16,
                ..Default::default()
            };
            let refresh = (follow_refresh
                && EnumDisplaySettingsW(info.szDevice.as_ptr(), ENUM_CURRENT_SETTINGS, &mut mode)
                    != 0
                && mode.dmDisplayFrequency > 1)
                .then_some(mode.dmDisplayFrequency.min(480));
            Some(Self {
                handle: handle as usize,
                size: (width, height),
                refresh,
            })
        }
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
