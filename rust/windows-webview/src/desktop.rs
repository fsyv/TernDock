use windows::Win32::{
    Foundation::HWND,
    System::{
        SystemInformation::{ComputerNameDnsHostname, GetComputerNameExW, OSVERSIONINFOW},
        WindowsProgramming::GetUserNameW,
    },
    UI::{
        Controls::{
            TASKDIALOG_BUTTON, TASKDIALOGCONFIG, TASKDIALOGCONFIG_0, TD_WARNING_ICON,
            TDF_ALLOW_DIALOG_CANCELLATION, TaskDialogIndirect,
        },
        WindowsAndMessaging::IDCANCEL,
    },
};
use windows_core::{HSTRING, PCWSTR, PWSTR};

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
