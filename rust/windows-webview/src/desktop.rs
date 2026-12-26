use std::os::windows::ffi::OsStrExt;
use std::path::Path;
use std::ptr::NonNull;

use windows::Win32::{
    Foundation::{E_POINTER, HWND, RPC_E_CHANGED_MODE},
    System::{
        Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
        SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW, OSVERSIONINFOW},
        WindowsProgramming::GetUserNameW,
    },
    UI::{
        Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_WARNING_ICON,
            TDF_ALLOW_DIALOG_CANCELLATION, TaskDialogIndirect,
        },
        Shell::{Common::ITEMIDLIST, SHOpenFolderAndSelectItems, SHParseDisplayName},
        WindowsAndMessaging::IDCANCEL,
    },
};
use windows_core::{Error, HSTRING, PCWSTR, PWSTR, Result};

pub(crate) struct ItemId(NonNull<ITEMIDLIST>);

impl ItemId {
    pub(crate) fn parse(path: &Path) -> Result<Self> {
        let display: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut id = std::ptr::null_mut();
        // SAFETY: The path is NUL-terminated and id is a writable Shell out parameter.
        unsafe { SHParseDisplayName(PCWSTR(display.as_ptr()), None, &mut id, 0, None)? };
        NonNull::new(id)
            .map(Self)
            .ok_or_else(|| Error::from_hresult(E_POINTER))
    }

    pub(crate) fn as_ptr(&self) -> *const ITEMIDLIST {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for ItemId {
    fn drop(&mut self) {
        // SAFETY: This guard owns the ID list allocated by SHParseDisplayName.
        unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast())) };
    }
}

pub fn reveal_file(path: &Path) -> std::io::Result<()> {
    // SAFETY: COM is initialized and balanced on this same thread.
    let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    if initialized != RPC_E_CHANGED_MODE {
        initialized.ok().map_err(std::io::Error::other)?;
    }

    let selected = ItemId::parse(path).and_then(|item| {
        // SAFETY: The absolute ID stays live through the call. An empty selection
        // tells Explorer to open the parent and select this exact item.
        unsafe { SHOpenFolderAndSelectItems(item.as_ptr(), None, 0) }
    });
    if initialized.is_ok() {
        // SAFETY: CoInitializeEx succeeded on this thread, including S_FALSE.
        unsafe { CoUninitialize() };
    }
    selected.map_err(std::io::Error::other)
}

/// WebView2 can reset its click count when the UI below the pointer changes.
/// Return the user's native double-click interval and rectangle in pixels.
pub fn double_click_metrics() -> [u32; 3] {
    use windows_sys::Win32::UI::{
        Input::KeyboardAndMouse::GetDoubleClickTime,
        WindowsAndMessaging::{GetSystemMetrics, SM_CXDOUBLECLK, SM_CYDOUBLECLK},
    };
    // SAFETY: These read-only user32 calls take no pointers.
    unsafe {
        [
            GetDoubleClickTime(),
            GetSystemMetrics(SM_CXDOUBLECLK).max(1) as u32,
            GetSystemMetrics(SM_CYDOUBLECLK).max(1) as u32,
        ]
    }
}

pub fn build_number() -> Option<u32> {
    let mut version = OSVERSIONINFOW {
        dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32,
        ..Default::default()
    };
    // SAFETY: RtlGetVersion writes to the version structure of the declared size.
    unsafe { windows::Wdk::System::SystemServices::RtlGetVersion(&mut version) }
        .is_ok()
        .then_some(version.dwBuildNumber)
}

pub fn local_identity() -> (String, String) {
    let mut hostname = [0u16; 256];
    let mut username = [0u16; 257];
    let mut hostname_len = hostname.len() as u32;
    let mut username_len = username.len() as u32;
    // SAFETY: Each length points to the byte-compatible count of UTF-16 units
    // available in its own writable, stack-allocated buffer.
    let (has_host, has_user) = unsafe {
        (
            GetComputerNameExW(
                ComputerNameDnsHostname,
                Some(PWSTR(hostname.as_mut_ptr())),
                &mut hostname_len,
            )
            .is_ok(),
            GetUserNameW(Some(PWSTR(username.as_mut_ptr())), &mut username_len).is_ok(),
        )
    };
    let name = |buffer: &[u16], found: bool| -> String {
        if !found {
            return String::new();
        }
        let length = buffer
            .iter()
            .position(|character| *character == 0)
            .unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..length])
    };
    (name(&username, has_user), name(&hostname, has_host))
}

pub fn confirm_close(hwnd: isize, title: &str, message: &str, cancel: &str, close: &str) -> bool {
    let title = HSTRING::from(title);
    let message = HSTRING::from(message);
    let cancel = HSTRING::from(cancel);
    let close = HSTRING::from(close);
    const CLOSE_BUTTON: i32 = 101;
    let buttons = [
        TASKDIALOG_BUTTON {
            nButtonID: IDCANCEL.0,
            pszButtonText: PCWSTR(cancel.as_ptr()),
        },
        TASKDIALOG_BUTTON {
            nButtonID: CLOSE_BUTTON,
            pszButtonText: PCWSTR(close.as_ptr()),
        },
    ];
    let configuration = TASKDIALOGCONFIG {
        cbSize: size_of::<TASKDIALOGCONFIG>() as u32,
        hwndParent: HWND(hwnd as _),
        dwFlags: TDF_ALLOW_DIALOG_CANCELLATION,
        pszWindowTitle: PCWSTR(title.as_ptr()),
        Anonymous1: TASKDIALOGCONFIG_0 {
            pszMainIcon: TD_WARNING_ICON,
        },
        pszContent: PCWSTR(message.as_ptr()),
        cButtons: buttons.len() as u32,
        pButtons: buttons.as_ptr(),
        nDefaultButton: IDCANCEL.0,
        ..Default::default()
    };
    let mut button = IDCANCEL.0;
    // SAFETY: Invoked on the owning window's UI thread. The dialog is synchronous
    // and every pointer in the configuration stays valid for the complete call.
    unsafe { TaskDialogIndirect(&configuration, Some(&mut button), None, None) }.is_ok()
        && button == CLOSE_BUTTON
}
