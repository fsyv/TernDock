//! Windows reserves these chords before WebView2 or winit sees them.
//! Only the owner UI thread can install a grab, and only while its remote
//! surface has focus. Never queue text, injected input or background keys.
use std::cell::RefCell;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, VK_0, VK_9, VK_A, VK_CONTROL, VK_DOWN, VK_ESCAPE, VK_F4, VK_LWIN,
            VK_OEM_COMMA, VK_OEM_PERIOD, VK_PRIOR, VK_RETURN, VK_RWIN, VK_SPACE, VK_TAB, VK_Z,
        },
        WindowsAndMessaging::{
            CallNextHookEx, GetForegroundWindow, HHOOK, IsIconic, IsWindowVisible, KBDLLHOOKSTRUCT,
            LLKHF_ALTDOWN, LLKHF_EXTENDED, LLKHF_INJECTED, LLKHF_UP, SetWindowsHookExW,
            UnhookWindowsHookEx, WH_KEYBOARD_LL,
        },
    },
};

#[derive(Clone, Copy)]
pub struct Shortcut {
    pub vk: u16,
    pub scan: u32,
    pub down: bool,
    pub repeat: bool,
    #[allow(dead_code)] // Only the WebView needs explicit modifier flags.
    pub meta: bool,
    pub alt: bool,
    #[allow(dead_code)]
    pub ctrl: bool,
}

struct Grab {
    owner: isize,
    hook: HHOOK,
    held: [bool; 256],
    forward: Box<dyn Fn(Shortcut) -> bool>,
}

thread_local! {
    static ACTIVE: RefCell<Option<Grab>> = const { RefCell::new(None) };
}

impl Drop for Grab {
    fn drop(&mut self) {
        // SAFETY: This handle belongs exclusively to this grab.
        unsafe {
            UnhookWindowsHookEx(self.hook);
        }
    }
}

pub fn release(owner: isize) {
    ACTIVE.with(|slot| {
        let mut current = slot.borrow_mut();
        if current.as_ref().is_some_and(|g| g.owner == owner) {
            current.take();
        }
    });
}

pub fn capture(owner: isize, forward: impl Fn(Shortcut) -> bool + 'static) -> std::io::Result<()> {
    if owner == 0 {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    ACTIVE.with(|slot| {
        let mut current = slot.borrow_mut();
        if current.as_ref().is_some_and(|g| g.owner == owner) {
            return Ok(());
        }
        current.take();
        // SAFETY: A low-level hook runs in the installing thread's message loop.
        let hook =
            unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(dispatch), std::ptr::null_mut(), 0) };
        if hook.is_null() {
            return Err(std::io::Error::last_os_error());
        }
        *current = Some(Grab {
            owner,
            hook,
            held: [false; 256],
            forward: Box::new(forward),
        });
        Ok(())
    })
}

fn route(
    held: &mut [bool; 256],
    key: &KBDLLHOOKSTRUCT,
    ctrl: bool,
    forward: &dyn Fn(Shortcut) -> bool,
) -> bool {
    if key.flags & LLKHF_INJECTED != 0 || key.vkCode >= 256 {
        return false;
    }
    let vk = key.vkCode as u16;
    let down = key.flags & LLKHF_UP == 0;
    let alt = key.flags & LLKHF_ALTDOWN != 0;
    let meta = held[VK_LWIN as usize] || held[VK_RWIN as usize];
    let previous = held[vk as usize];
    let win = matches!(vk, VK_LWIN | VK_RWIN);
    let win_chord = meta
        && matches!(
            vk, VK_0..=VK_9 | VK_A..=VK_Z | VK_PRIOR..=VK_DOWN | VK_TAB | VK_SPACE
                | VK_ESCAPE | VK_RETURN | VK_OEM_COMMA | VK_OEM_PERIOD
        );
    let alt_chord = alt && matches!(vk, VK_TAB | VK_ESCAPE | VK_F4 | VK_SPACE);
    let reserved = win || win_chord || alt_chord || (ctrl && vk == VK_ESCAPE);
    // Keep matching key-ups on the same route even if the modifier went up first.
    if !previous && !(down && reserved) {
        return false;
    }
    let scan = (key.scanCode & 0xff) | ((key.flags & LLKHF_EXTENDED) << 8);
    let other_win = if vk == VK_LWIN { VK_RWIN } else { VK_LWIN };
    let sent = forward(Shortcut {
        vk,
        scan,
        down,
        repeat: previous && down,
        alt,
        ctrl,
        meta: if win {
            down || held[other_win as usize]
        } else {
            meta
        },
    });
    held[vk as usize] = down && (sent || previous);
    sent || previous
}

unsafe extern "system" fn dispatch(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    if code == 0 && l != 0 {
        // SAFETY: For HC_ACTION, Windows supplies a KBDLLHOOKSTRUCT for this call.
        let key = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let consumed = ACTIVE.try_with(|slot| {
            let Ok(mut guard) = slot.try_borrow_mut() else {
                return false;
            };
            let Some(g) = guard.as_mut() else {
                return false;
            };
            let hwnd = g.owner as HWND;
            // SAFETY: Read-only checks. A destroyed or hidden owner cannot take input.
            unsafe {
                if GetForegroundWindow() != hwnd
                    || IsIconic(hwnd) != 0
                    || IsWindowVisible(hwnd) == 0
                {
                    g.held.fill(false);
                    return false;
                }
                route(
                    &mut g.held,
                    key,
                    GetAsyncKeyState(VK_CONTROL as i32) < 0,
                    &g.forward,
                )
            }
        });
        if matches!(consumed, Ok(true)) {
            return 1;
        }
    }
    // SAFETY: Forward the original event unchanged to the remaining hooks.
    unsafe { CallNextHookEx(std::ptr::null_mut(), code, w, l) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[test]
    fn native_registration_is_released_only_by_its_owner() {
        // HWND_MESSAGE can never be the foreground desktop window. Exercise
        // registration and teardown without taking over any physical input.
        let owner = windows_sys::Win32::UI::WindowsAndMessaging::HWND_MESSAGE as isize;
        capture(owner, |_| false).unwrap();
        release(0);
        ACTIVE.with(|slot| assert!(slot.borrow().is_some()));
        release(owner);
        ACTIVE.with(|slot| assert!(slot.borrow().is_none()));
    }

    #[test]
    fn win_d_preserves_order_and_releases_even_when_win_goes_up_first() {
        let mut held = [false; 256];
        let sent = RefCell::new(Vec::new());
        let forward = |key: Shortcut| {
            sent.borrow_mut()
                .push((key.vk, key.down, key.repeat, key.meta));
            true
        };
        let mut key = KBDLLHOOKSTRUCT::default();
        for (vk, flags) in [
            (VK_LWIN, 0),
            (0x44, 0),
            (0x44, 0),
            (VK_LWIN, LLKHF_UP),
            (0x44, LLKHF_UP),
        ] {
            key.vkCode = vk.into();
            key.flags = flags;
            assert!(route(&mut held, &key, false, &forward));
        }
        assert_eq!(
            *sent.borrow(),
            [
                (VK_LWIN, true, false, true),
                (0x44, true, false, true),
                (0x44, true, true, true),
                (VK_LWIN, false, false, false),
                (0x44, false, false, false)
            ]
        );
        assert!(!held.contains(&true));
    }

    #[test]
    fn only_reserved_chords_take_the_native_route() {
        let mut held = [false; 256];
        let mut key = KBDLLHOOKSTRUCT::default();
        for vk in [0x44, VK_TAB, VK_F4, VK_ESCAPE, VK_SPACE] {
            key.vkCode = vk.into();
            assert!(!route(&mut held, &key, false, &|_| panic!(
                "ordinary input"
            )));
        }
        key.vkCode = VK_RWIN.into();
        key.flags = LLKHF_INJECTED;
        assert!(!route(&mut held, &key, false, &|_| panic!(
            "injected input"
        )));
        key.flags = 0;
        assert!(!route(&mut held, &key, false, &|_| false));
        assert!(!held.contains(&true));
        key.vkCode = VK_TAB.into();
        key.flags = LLKHF_ALTDOWN;
        assert!(route(&mut held, &key, false, &|k| k.alt && k.down));
        key.flags = LLKHF_UP;
        assert!(route(&mut held, &key, false, &|k| !k.down));
        assert!(!held.contains(&true));
        key.vkCode = VK_ESCAPE.into();
        key.flags = 0;
        assert!(route(&mut held, &key, true, &|k| k.ctrl && !k.alt));
    }
}
