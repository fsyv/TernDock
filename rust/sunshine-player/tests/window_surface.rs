//! Real Win32 parenting, focus, and hit-region regression. Run with
//! cargo test --test window_surface -- --ignored on a Windows workstation.
#![cfg(windows)]

#[path = "../../windows-webview/src/stream_surface.rs"]
mod stream_surface;

use std::{ffi::c_void, ptr::null_mut};
use stream_surface::Surface;
use windows_sys::Win32::{
    Foundation::{HANDLE, POINT, RECT},
    Graphics::Gdi::{ClientToScreen, CreateRectRgn, DeleteObject, GetWindowRgn, PtInRegion},
    System::Threading::GetCurrentThreadId,
    UI::{
        HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext},
        Input::KeyboardAndMouse::{GetActiveWindow, GetFocus, SetFocus},
        WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, GA_ROOT, GetAncestor, GetClientRect, IsWindowVisible,
            WS_CHILD, WS_POPUP, WS_VISIBLE,
        },
    },
};

// Test-only declarations. No ability to switch the user's desktop is needed
// or requested, and the player has no dependency on these desktop APIs.
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateDesktopW(
        name: *const u16,
        device: *const u16,
        mode: *const c_void,
        flags: u32,
        access: u32,
        security: *const c_void,
    ) -> HANDLE;
    fn GetThreadDesktop(thread: u32) -> HANDLE;
    fn SetThreadDesktop(desktop: HANDLE) -> i32;
    fn CloseDesktop(desktop: HANDLE) -> i32;
}

#[test]
#[ignore = "requires permission to create an isolated Win32 test desktop"]
fn embedded_focus_and_scaled_settings_cutout() {
    // A fresh thread owns the test desktop and all three test windows. In
    // particular, no SetFocus calls can reach an existing TD or user window.
    let name: Vec<u16> = format!("TernDockWindowTest-{}\0", std::process::id())
        .encode_utf16()
        .collect();
    let desktop = unsafe {
        // READOBJECTS | CREATEWINDOW | CREATEMENU | ENUMERATE | WRITEOBJECTS
        CreateDesktopW(name.as_ptr(), null_mut(), null_mut(), 0, 0xc7, null_mut())
    };
    assert!(!desktop.is_null(), "{}", std::io::Error::last_os_error());
    let handle = desktop as usize;
    let result = std::thread::spawn(move || unsafe {
        let desktop = handle as HANDLE;
        assert_ne!(SetThreadDesktop(desktop), 0);
        assert_eq!(GetThreadDesktop(GetCurrentThreadId()), desktop);
        SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let class: Vec<_> = "STATIC\0".encode_utf16().collect();
        let create = |style, parent| {
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                null_mut(),
                style,
                0,
                0,
                3840,
                2160,
                parent,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            assert!(!window.is_null());
            window
        };
        let root = create(WS_POPUP | WS_VISIBLE, null_mut());
        let webview = create(WS_CHILD | WS_VISIBLE, root);
        let player = create(WS_POPUP, null_mut());
        let surface = Surface::new(player as isize, std::process::id()).unwrap();
        // A 2560x1440 CSS viewport at 150% with a 330px sidebar and a 108px
        // header. The settings overlay extends 12 CSS pixels above the video.
        let place = |cutouts: &[[i32; 5]], visible| {
            surface
                .place(root as isize, [495, 162, 3345, 1998], cutouts, visible)
                .unwrap();
        };
        place(&[], true);
        assert_eq!(GetAncestor(player, GA_ROOT), root);
        SetFocus(webview);
        assert_eq!(GetFocus(), webview);
        SetFocus(player);
        assert_eq!(GetFocus(), player);
        assert_eq!(GetActiveWindow(), root);

        SetFocus(webview);
        place(&[[2925, 144, 915, 1290, 0]], true);
        assert_eq!(GetFocus(), webview);
        let mut size = RECT::default();
        let mut origin = POINT::default();
        assert_ne!(GetClientRect(player, &mut size), 0);
        assert_ne!(ClientToScreen(player, &mut origin), 0);
        assert_eq!(
            (origin.x, origin.y, size.right, size.bottom),
            (495, 162, 3345, 1998)
        );
        let region = CreateRectRgn(0, 0, 0, 0);
        assert_ne!(GetWindowRgn(player, region), 0);
        assert_ne!(PtInRegion(region, 2429, 22), 0);
        assert_eq!(PtInRegion(region, 2430, 22), 0);
        assert_eq!(PtInRegion(region, 3344, 1271), 0);
        assert_ne!(PtInRegion(region, 3344, 1272), 0);
        // The centered pixels along all four edges belong to the menu.
        // Its transparent corners and the adjacent pixels must still show video.
        // rounded-md at 100%, 125%, 150%, 200%, plus the larger toolbar.
        for radius in [8, 11, 13, 17, 32] {
            place(&[[595, 212, 192, 134, radius]], true);
            assert_ne!(GetWindowRgn(player, region), 0);
            for (x, y) in [
                (100, 50),
                (291, 50),
                (100, 183),
                (291, 183),
                (99, 100),
                (292, 100),
                (190, 49),
                (190, 184),
            ] {
                assert_ne!(PtInRegion(region, x, y), 0, "video at {x},{y} r={radius}");
            }
            for (x, y) in [(100, 100), (291, 100), (190, 50), (190, 183), (190, 100)] {
                assert_eq!(PtInRegion(region, x, y), 0, "menu at {x},{y} r={radius}");
            }
        }
        // A dropdown extending past the settings panel must not punch video
        // back through the overlap. Clip to the viewport after rounding.
        place(&[[595, 212, 192, 134, 12], [535, 152, 120, 160, 16]], true);
        assert_ne!(GetWindowRgn(player, region), 0);
        assert_eq!(PtInRegion(region, 100, 50), 0);
        assert_eq!(PtInRegion(region, 100, 0), 0);
        assert_ne!(PtInRegion(region, 291, 50), 0);
        place(&[], true);
        assert_ne!(GetWindowRgn(player, region), 0);
        assert_ne!(PtInRegion(region, 2430, 22), 0);
        DeleteObject(region);
        place(&[], false);
        assert_eq!(IsWindowVisible(player), 0);
        DestroyWindow(root);
    })
    .join();
    assert_ne!(unsafe { CloseDesktop(desktop) }, 0);
    result.unwrap();
}
