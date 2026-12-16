use std::num::NonZeroUsize;

use webview2_com::Microsoft::Web::WebView2::Win32::{
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO, COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
    COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT, ICoreWebView2_13, ICoreWebView2Controller,
    ICoreWebView2Settings3,
};
use windows::{
    Data::Xml::Dom::XmlDocument,
    Foundation::TypedEventHandler,
    UI::Notifications::{ToastNotification, ToastNotificationManager},
    Win32::{
        Foundation::{COLORREF, ERROR_SUCCESS, GetLastError, HWND, SetLastError},
        UI::WindowsAndMessaging::{
            GWL_EXSTYLE, GetForegroundWindow, GetSystemMetrics, GetWindowLongPtrW, LWA_ALPHA,
            SM_CXSMICON, SetLayeredWindowAttributes, SetWindowLongPtrW, WS_EX_LAYERED,
        },
    },
    core::{Error, HSTRING, Interface, Result},
};

fn set_style(window: HWND, style: isize) -> Result<()> {
    // SAFETY: The caller supplies a native window it owns. Changing extended
    // style does not access or replace its window procedure.
    let success = unsafe {
        SetLastError(ERROR_SUCCESS);
        SetWindowLongPtrW(window, GWL_EXSTYLE, style) != 0 || GetLastError() == ERROR_SUCCESS
    };
    if success {
        Ok(())
    } else {
        Err(Error::from_thread())
    }
}

/// WebView2 can miss movement along a borderless window's resize margin.
/// Only report a free pointer at the top of our foreground client area.
pub fn pointer_at_top(host: isize, scale: f64, center_only: bool) -> bool {
    use windows_sys::Win32::{
        Foundation::{POINT, RECT},
        Graphics::Gdi::ScreenToClient,
        UI::{
            Input::KeyboardAndMouse::{
                GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2,
            },
            WindowsAndMessaging::{
                CURSOR_SHOWING, CURSORINFO, GetClientRect, GetCursorInfo, GetCursorPos,
                GetForegroundWindow, IsIconic,
            },
        },
    };
    let hwnd = host as *mut std::ffi::c_void;
    let mut pt = POINT::default();
    let mut rect = RECT::default();
    let mut cursor = CURSORINFO {
        cbSize: std::mem::size_of::<CURSORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: The caller supplies its own window handle. Output buffers live
    // for the calls, and a closed window or unavailable desktop returns false.
    unsafe {
        !hwnd.is_null()
            && GetForegroundWindow() == hwnd
            && IsIconic(hwnd) == 0
            && GetCursorPos(&mut pt) != 0
            && ScreenToClient(hwnd, &mut pt) != 0
            && GetClientRect(hwnd, &mut rect) != 0
            && (0..rect.right).contains(&pt.x)
            && (!center_only || f64::from((pt.x - rect.right / 2).abs()) <= 120.0 * scale)
            && (0..rect.bottom).contains(&pt.y)
            && f64::from(pt.y) <= 10.0 * scale
            // A game may confine an invisible cursor to this very edge.
            && (!center_only || (GetCursorInfo(&mut cursor) != 0 && cursor.flags & CURSOR_SHOWING != 0))
            && [VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2]
                .into_iter()
                .all(|button| GetAsyncKeyState(i32::from(button)) >= 0)
    }
}

/// Route browser accelerators to the remote-desktop page while its host is focused.
pub fn set_keyboard_grab(
    controller: &ICoreWebView2Controller,
    host: isize,
    requested: bool,
) -> Result<bool> {
    // The controller and host are obtained from the same WebView on its UI thread.
    unsafe {
        let active = requested && GetForegroundWindow() == HWND(host as *mut _);
        let settings: ICoreWebView2Settings3 = controller.CoreWebView2()?.Settings()?.cast()?;
        settings.SetAreBrowserAcceleratorKeysEnabled(!active)?;
        Ok(active)
    }
}

#[derive(Clone, Copy)]
pub enum ZoomAction {
    In,
    Out,
    Reset,
}

fn next_zoom_factor(current: f64, action: ZoomAction) -> Option<f64> {
    const FACTORS: [f64; 16] = [
        0.25, 0.33, 0.5, 0.67, 0.75, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
    ];
    let current = if current.is_finite() { current } else { 1.0 };
    match action {
        ZoomAction::In => FACTORS.into_iter().find(|factor| *factor > current + 0.0001),
        ZoomAction::Out => FACTORS.into_iter().rev().find(|factor| *factor < current - 0.0001),
        ZoomAction::Reset => Some(1.0),
    }
}

/// Reads the app's page zoom on the WebView's UI thread.
pub fn zoom_factor(controller: &ICoreWebView2Controller) -> Result<f64> {
    let mut zoom = 1.0;
    // SAFETY: The controller is live on its WebView2 UI apartment.
    unsafe { controller.ZoomFactor(&mut zoom)? };
    Ok(zoom)
}

/// Uses the source application's page zoom steps without changing browser shortcuts.
pub fn adjust_zoom(controller: &ICoreWebView2Controller, action: ZoomAction) -> Result<()> {
    if let Some(factor) = next_zoom_factor(zoom_factor(controller)?, action) {
        // SAFETY: The controller is live on its WebView2 UI apartment.
        unsafe { controller.SetZoomFactor(factor)? };
    }
    Ok(())
}

/// Applies global opacity to the top-level app window on its Windows UI thread.
pub fn set_opacity(handle: NonZeroUsize, alpha: u8) -> Result<()> {
    let window = HWND(handle.get() as *mut _);
    let layered = WS_EX_LAYERED.0 as isize;
    // SAFETY: HWND originates from the app window and the call only queries its style.
    let style = unsafe {
        SetLastError(ERROR_SUCCESS);
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        if style == 0 && GetLastError() != ERROR_SUCCESS {
            return Err(Error::from_thread());
        }
        style
    };
    if alpha == 255 {
        return if style & layered == 0 {
            Ok(())
        } else {
            set_style(window, style & !layered)
        };
    }
    let added = style & layered == 0;
    if added {
        set_style(window, style | layered)?;
    }
    // SAFETY: The window is layered and Windows interprets the u8 as an alpha value.
    let applied = unsafe { SetLayeredWindowAttributes(window, COLORREF(0), alpha, LWA_ALPHA) };
    if applied.is_err() && added {
        let _ = set_style(window, style);
    }
    applied
}

pub fn small_icon_size() -> u32 {
    // SAFETY: This GetSystemMetrics query has no pointer parameters.
    unsafe { GetSystemMetrics(SM_CXSMICON).max(16) as u32 }
}

pub fn set_webview_theme(controller: &ICoreWebView2Controller, dark: Option<bool>) -> Result<()> {
    let scheme = match dark {
        Some(true) => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_DARK,
        Some(false) => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_LIGHT,
        None => COREWEBVIEW2_PREFERRED_COLOR_SCHEME_AUTO,
    };
    // SAFETY: The controller is live on its WebView2 UI apartment.
    unsafe {
        let webview: ICoreWebView2_13 = controller.CoreWebView2()?.cast()?;
        webview.Profile()?.SetPreferredColorScheme(scheme)
    }
}

pub struct Toast(ToastNotification, i64);

impl Drop for Toast {
    fn drop(&mut self) {
        let _ = self.0.RemoveActivated(self.1);
    }
}

fn escape_xml(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn show_toast(
    app_id: &str,
    title: &str,
    body: &str,
    activate: impl Fn() + Send + 'static,
) -> Result<Toast> {
    let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id))?;
    let xml = XmlDocument::new()?;
    xml.LoadXml(&HSTRING::from(format!(
        "<toast><visual><binding template=\"ToastGeneric\"><text>{}</text><text>{}</text></binding></visual></toast>",
        escape_xml(title), escape_xml(body),
    )))?;
    let toast = ToastNotification::CreateToastNotification(&xml)?;
    let token = toast.Activated(&TypedEventHandler::new(move |_, _| {
        activate();
        Ok(())
    }))?;
    let toast = Toast(toast, token);
    notifier.Show(&toast.0)?;
    Ok(toast)
}
