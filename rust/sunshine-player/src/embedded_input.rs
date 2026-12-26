//! winit's Windows focus and cursor-grab tests assume a top-level window.
//! The player becomes a WS_CHILD of TD, so activation belongs to its root
//! while keyboard focus belongs to the actual child in the shared input queue.
use super::{EventLoop, InputRouter, MouseButton};
use std::{cell::RefCell, collections::VecDeque, num::NonZeroIsize};
use winit::platform::windows::EventLoopBuilderExtWindows;
use windows_sys::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, ScreenToClient},
    UI::{
        Input::KeyboardAndMouse::{GetFocus, IsWindowEnabled, SetFocus},
        WindowsAndMessaging::{
            ClipCursor, GA_ROOT, GetAncestor, GetClientRect, GetClipCursor, GetCursorPos,
            GetForegroundWindow, IsIconic, IsWindowVisible, MSG, PostMessageW, WM_KEYDOWN, WM_KEYUP,
            WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_RBUTTONDOWN,
            WM_RBUTTONUP, WM_XBUTTONDOWN, WM_XBUTTONUP,
        },
    },
};

fn visible_root(child: HWND) -> Option<HWND> {
    unsafe {
        let root = GetAncestor(child, GA_ROOT);
        (!root.is_null() && IsIconic(root) == 0 && IsWindowVisible(child) != 0).then_some(root)
    }
}

pub(super) fn visible(window: NonZeroIsize) -> bool {
    visible_root(window.get() as HWND).is_some()
}

fn foreground(child: HWND) -> bool {
    visible_root(child)
        .is_some_and(|root| unsafe { GetForegroundWindow() == root && IsWindowEnabled(child) != 0 })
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
        let flags = 1
            | (key.scan << 16)
            | (u32::from(key.alt) << 29)
            | (u32::from(key.repeat || !key.down) << 30)
            | (u32::from(!key.down) << 31);
        unsafe {
            PostMessageW(
                window.get() as HWND,
                message,
                key.vk as usize,
                flags as isize,
            ) != 0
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

// winit forwards MouseInput without the client coordinates on WM_*BUTTON.
// When the video thread is busy, GetCursorPos at dispatch time can be the
// *end* of the drag for both events. winit can buffer events on reentry, so
// retain the two ends independently until their MouseInput callbacks.
#[derive(Clone, Copy)]
struct ButtonPosition {
    window: HWND,
    button: MouseButton,
    pressed: bool,
    point: (f64, f64),
}

impl ButtonPosition {
    fn decode(msg: &MSG) -> Option<Self> {
        let (button, pressed) = match msg.message {
            WM_LBUTTONDOWN | WM_LBUTTONUP => (MouseButton::Left, msg.message == WM_LBUTTONDOWN),
            WM_RBUTTONDOWN | WM_RBUTTONUP => (MouseButton::Right, msg.message == WM_RBUTTONDOWN),
            WM_MBUTTONDOWN | WM_MBUTTONUP => (MouseButton::Middle, msg.message == WM_MBUTTONDOWN),
            WM_XBUTTONDOWN | WM_XBUTTONUP => {
                let button = match (msg.wParam >> 16) as u16 {
                    1 => MouseButton::X1,
                    2 => MouseButton::X2,
                    _ => return None,
                };
                (button, msg.message == WM_XBUTTONDOWN)
            }
            _ => return None,
        };
        // Captured mouse coordinates can be negative outside the player.
        Some(Self {
            window: msg.hwnd,
            button,
            pressed,
            point: (
                f64::from(msg.lParam as i16),
                f64::from((msg.lParam >> 16) as i16),
            ),
        })
    }
}

thread_local! {
    static BUTTONS: RefCell<VecDeque<ButtonPosition>> = const { RefCell::new(VecDeque::new()) };
}

fn remember_button(msg: &MSG) {
    if let Some(position) = ButtonPosition::decode(msg) {
        BUTTONS.with_borrow_mut(|queue| {
            // Only a few transitions can be pending. Bound memory even
            // when a native dialog handles messages outside the player.
            if queue.len() == 32 {
                queue.pop_front();
            }
            queue.push_back(position);
        });
    }
}

pub(super) fn event_loop<T: 'static>() -> Result<EventLoop<T>, String> {
    EventLoop::<T>::with_user_event()
        .with_msg_hook(|msg| {
            // SAFETY: winit supplies the address of a live MSG for this callback.
            let msg = unsafe { &*msg.cast::<MSG>() };
            remember_button(msg);
            false
        })
        .build()
        .map_err(|e| e.to_string())
}

// Called before any activation-only click returns early. Updating the
// pointer does not send input or take focus. InputRouter::button will
// issue a single position followed by the transition once authorized.
pub(super) fn prepare_button(
    input: &mut InputRouter,
    window: Option<NonZeroIsize>,
    button: MouseButton,
    pressed: bool,
    locked: bool,
) {
    let Some(hwnd) = window else { return };
    let position = BUTTONS.with_borrow_mut(|queue| {
        let index = queue.iter().position(|m| {
            m.window == hwnd.get() as HWND && m.button == button && m.pressed == pressed
        })?;
        queue.remove(index).map(|m| m.point)
    });
    if locked {
        return;
    }
    // A first click delivered outside the ordinary event loop may have
    // no prior move. Do not replace an existing queued pointer position.
    let position = position.or_else(|| {
        if pressed && !input.pointer_over_video() {
            pointer(hwnd)
        } else {
            None
        }
    });
    if let Some((x, y)) = position {
        let _ = input.pointer_moved(x, y);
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
    use super::super::{InputEvent, PointerMode, VideoRect};

    fn event(window: NonZeroIsize, message: u32, x: i16, y: i16) {
        let msg = MSG {
            hwnd: window.get() as HWND,
            message,
            lParam: (x as u16 as isize) | ((y as u16 as isize) << 16),
            ..Default::default()
        };
        remember_button(&msg);
    }

    fn button_events(
        input: &mut InputRouter,
        window: Option<NonZeroIsize>,
        button: MouseButton,
        pressed: bool,
        locked: bool,
    ) -> Vec<InputEvent> {
        prepare_button(input, window, button, pressed, locked);
        input.button(button, pressed)
    }

    #[test]
    fn fast_drag_keeps_both_endpoints_even_if_all_intermediate_moves_were_coalesced() {
        let hwnd = NonZeroIsize::new(123).unwrap();
        let mut input = InputRouter::default();
        input.focus_changed(true);
        input.set_video_rect(VideoRect::new(0., 0., 1282., 722.));
        for (start, end) in [(373, 281), (281, 373)] {
            input.pointer_moved(f64::from(end), 196.);
            event(hwnd, WM_LBUTTONDOWN, start, 196);
            event(hwnd, WM_LBUTTONUP, end, 196);
            for (x, pressed) in [(start, true), (end, false)] {
                let button = MouseButton::Left;
                assert_eq!(
                    button_events(&mut input, Some(hwnd), button, pressed, false),
                    [
                        InputEvent::MoveAbsolute { x, y: 196, width: 1282, height: 722 },
                        InputEvent::Button { button, pressed },
                    ]
                );
                assert_eq!(input.has_active_drag(), pressed);
            }
            assert!(BUTTONS.with_borrow(VecDeque::is_empty));
        }
    }

    #[test]
    fn captured_release_outside_clamps_but_an_outside_press_does_not_click() {
        let hwnd = NonZeroIsize::new(123).unwrap();
        let mut input = InputRouter::default();
        input.focus_changed(true);
        input.set_video_rect(VideoRect::new(20., 10., 200., 150.));
        let left = MouseButton::Left;
        event(hwnd, WM_LBUTTONDOWN, 19, 20);
        assert!(button_events(&mut input, Some(hwnd), left, true, false).is_empty());
        event(hwnd, WM_LBUTTONDOWN, 80, 40);
        let _ = button_events(&mut input, Some(hwnd), left, true, false);
        input.pointer_left();
        event(hwnd, WM_LBUTTONUP, -15, 180);
        assert_eq!(
            button_events(&mut input, Some(hwnd), left, false, false),
            [
                InputEvent::MoveAbsolute { x: 0, y: 149, width: 200, height: 150 },
                InputEvent::Button { button: left, pressed: false },
            ]
        );
        assert!(input.focus_changed(false).is_empty());
    }

    #[test]
    fn stale_coordinate_cannot_cross_windows_focus_loss_or_locked_mode() {
        let hwnd = NonZeroIsize::new(123).unwrap();
        let mut input = InputRouter::default();
        input.focus_changed(true);
        input.set_video_rect(VideoRect::new(0., 0., 1280., 720.));
        let here = input.pointer_moved(90., 70.).unwrap();
        let button = MouseButton::Left;
        event(NonZeroIsize::new(124).unwrap(), WM_LBUTTONDOWN, 320, 195);
        assert_eq!(button_events(&mut input, Some(hwnd), button, true, false)[0], here);
        assert_eq!(
            input.focus_changed(false),
            [InputEvent::Button { button, pressed: false }]
        );
        event(hwnd, WM_LBUTTONUP, 355, 240);
        assert!(button_events(&mut input, Some(hwnd), button, false, false).is_empty());
        input.focus_changed(true);
        input.set_pointer_mode(PointerMode::Locked);
        event(hwnd, WM_LBUTTONDOWN, 55, 33);
        assert_eq!(
            button_events(&mut input, Some(hwnd), button, true, true),
            [InputEvent::Button { button, pressed: true }]
        );
    }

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
