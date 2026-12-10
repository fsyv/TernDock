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
