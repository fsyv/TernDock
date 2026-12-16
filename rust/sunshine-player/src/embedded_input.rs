//! winit's Windows focus and cursor-grab tests assume a top-level window.
//! The player becomes a WS_CHILD of TD, so activation belongs to its root
//! while keyboard focus belongs to the actual child in the shared input queue.
use std::num::NonZeroIsize;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    UI::{
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus},
        WindowsAndMessaging::{
            ClipCursor, GA_ROOT, GetAncestor, GetClientRect, GetClipCursor, GetCursorPos,
            GetForegroundWindow, IsIconic, IsWindowVisible, PostMessageW, WM_KEYDOWN, WM_KEYUP,
        },
    },
};

fn foreground(child: HWND) -> bool {
    unsafe {
        let root = GetAncestor(child, GA_ROOT);
        !root.is_null()
            && GetForegroundWindow() == root
            && IsIconic(root) == 0
            && IsWindowVisible(child) != 0
            && IsWindowEnabled(child) != 0
    }
}

// The player owns the focused winit window, including in embedded mode.
// Queue intercepted keys to that window only, never back to the system.
pub(super) fn system_shortcuts(window: NonZeroIsize, enabled: bool) {
    let root = unsafe { GetAncestor(window.get() as HWND, GA_ROOT) } as isize;
    if !enabled || !focused(window, false) {
        crate::system_keys::release(root);
        return;
    }
    let _ = crate::system_keys::capture(root, move |key| {
        if !focused(window, false) {
            return false;
        }
        let message = if key.down { WM_KEYDOWN } else { WM_KEYUP };
        let flags = 1 | (key.scan << 16)
            | (u32::from(key.alt) << 29)
            | (u32::from(key.repeat || !key.down) << 30)
            | (u32::from(!key.down) << 31);
        unsafe {
            PostMessageW(window.get() as HWND, message, key.vk as usize, flags as isize) != 0
        }
    });
}

/// Called only on the thread which created the child. Passive checks must
/// never take focus away from TD's menus or another foreground application.
pub(super) fn focused(window: NonZeroIsize, request: bool) -> bool {
    let child = window.get() as HWND;
    if !foreground(child) {
        return false;
    }
    unsafe {
        if GetFocus() == child {
            return true;
        }
        if !request {
            return false;
        }
        SetFocus(child);
        GetFocus() == child && foreground(child)
    }
}

pub(super) fn pointer(window: NonZeroIsize) -> Option<(f64, f64)> {
    let mut point = POINT::default();
    unsafe {
        (GetCursorPos(&mut point) != 0 && ScreenToClient(window.get() as HWND, &mut point) != 0)
            .then_some((f64::from(point.x), f64::from(point.y)))
    }
}

fn screen_rect(origin: POINT, size: RECT) -> Option<[i32; 4]> {
    // Coordinates are already in physical pixels, including on scaled displays.
    (size.right > 0 && size.bottom > 0).then_some([
        origin.x,
        origin.y,
        origin.x.checked_add(size.right)?,
        origin.y.checked_add(size.bottom)?,
    ])
}

fn client_bounds(window: NonZeroIsize) -> Option<[i32; 4]> {
    if !focused(window, false) {
        return None;
    }
    let child = window.get() as HWND;
    let mut origin = POINT::default();
    let mut size = RECT::default();
    unsafe {
        if GetClientRect(child, &mut size) == 0 || ClientToScreen(child, &mut origin) == 0 {
            return None;
        }
    }
    screen_rect(origin, size)
}

#[derive(Default)]
pub(super) struct Confinement(Option<[i32; 4]>);

impl Confinement {
    pub(super) fn update(&mut self, target: Option<NonZeroIsize>) {
        let next = target.and_then(client_bounds);
        if next == self.0 {
            return;
        }
        if let Some([left, top, right, bottom]) = next {
            let rect = RECT {
                left,
                top,
                right,
                bottom,
            };
            if unsafe { ClipCursor(&rect) } != 0 {
                self.0 = next;
                return;
            }
        }
        // Never clear a clip subsequently installed by another session.
        if let Some(previous) = self.0.take() {
            let mut clip = RECT::default();
            unsafe {
                if GetClipCursor(&mut clip) != 0
                    && previous == [clip.left, clip.top, clip.right, clip.bottom]
                {
                    ClipCursor(std::ptr::null());
                }
            }
        }
    }
}

impl Drop for Confinement {
    fn drop(&mut self) {
        self.update(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_child_stays_in_physical_pixels_on_a_monitor_left_of_the_primary() {
        let origin = POINT { x: -3840, y: 162 };
        let mut size = RECT {
            right: 3840,
            bottom: 1998,
            ..Default::default()
        };
        assert_eq!(screen_rect(origin, size), Some([-3840, 162, 0, 2160]));
        size.bottom = 0;
        assert_eq!(screen_rect(origin, size), None);
    }
}
