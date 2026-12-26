//! Query the monitor containing this particular window. A stream can be
//! detached, moved to a second monitor or reparented without a resize.
use windows_sys::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplaySettingsW, GetMonitorInfoW,
    MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromWindow,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Monitor {
    pub handle: usize,
    pub size: (u32, u32),
    pub refresh: Option<u32>,
}

impl Monitor {
    pub fn from_window(hwnd: isize, follow_refresh: bool) -> Option<Self> {
        if hwnd == 0 {
            return None;
        }
        // SAFETY: both output buffers have their documented size, the device
        // name lives through EnumDisplaySettingsW, and no OS handle is owned.
        unsafe {
            let handle = MonitorFromWindow(hwnd as *mut _, MONITOR_DEFAULTTONEAREST);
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
