use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;

use windows::Win32::Foundation::{E_POINTER, HWND};
use windows::Win32::System::Com::{CoTaskMemFree, IDataObject};
use windows::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_LINK, OleInitialize, OleUninitialize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::{
    BHID_DataObject, Common::ITEMIDLIST, SHCreateShellItemArrayFromIDLists, SHDoDragDrop,
    SHParseDisplayName,
};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::{Error, PCWSTR, Result};

fn window(hwnd: isize) -> HWND {
    HWND(hwnd as *mut c_void)
}

pub fn gesture_active(hwnd: isize) -> bool {
    // SAFETY: The queries only observe the foreground window and the current
    // button state. They do not hook, retain or synthesize input.
    unsafe {
        hwnd != 0
            && GetForegroundWindow() == window(hwnd)
            && GetAsyncKeyState(VK_LBUTTON.0.into()) < 0
            && GetAsyncKeyState(VK_ESCAPE.0.into()) >= 0
    }
}

struct Ole;

impl Ole {
    fn initialize() -> Result<Self> {
        // SAFETY: This method is called only on the window's UI thread and
        // balances successful initialization when the drag finishes.
        unsafe { OleInitialize(None)? };
        Ok(Self)
    }
}

impl Drop for Ole {
    fn drop(&mut self) {
        // SAFETY: A successful OleInitialize on this thread created this guard.
        unsafe { OleUninitialize() };
    }
}

struct ItemId(NonNull<ITEMIDLIST>);

impl ItemId {
    fn parse(path: &Path) -> Result<Self> {
        let display: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut id = std::ptr::null_mut();
        // SAFETY: display is a live NUL-terminated string of filesystem path
        // units, and id points to the output parameter expected by the shell.
        unsafe { SHParseDisplayName(PCWSTR(display.as_ptr()), None, &mut id, 0, None)? };
        NonNull::new(id)
            .map(Self)
            .ok_or_else(|| Error::from_hresult(E_POINTER))
    }
}

impl Drop for ItemId {
    fn drop(&mut self) {
        // SAFETY: A successful SHParseDisplayName allocated this item ID list
        // with the task allocator and the guard owns it uniquely.
        unsafe { CoTaskMemFree(Some(self.0.as_ptr().cast())) };
    }
}

fn data_object(items: &[ItemId]) -> Result<IDataObject> {
    let item_ids: Vec<*const ITEMIDLIST> = items
        .iter()
        .map(|item| item.0.as_ptr().cast_const())
        .collect();
    // SAFETY: All pointers are live absolute shell IDs owned by items.
    unsafe {
        let shell_items = SHCreateShellItemArrayFromIDLists(&item_ids)?;
        shell_items.BindToHandler(None, &BHID_DataObject)
    }
}

pub fn drag_files(
    hwnd: isize,
    paths: &[PathBuf],
    still_pending: impl FnOnce() -> bool,
) -> Result<bool> {
    let _ole = Ole::initialize()?;
    let items = paths
        .iter()
        .map(|path| ItemId::parse(path))
        .collect::<Result<Vec<_>>>()?;
    let payload = data_object(&items)?;
    if !gesture_active(hwnd) || !still_pending() {
        return Ok(false);
    }
    // SAFETY: Our OLE guard is active on the window thread. The input HWND
    // belongs to that window, and payload remains live through the drag loop.
    unsafe {
        SHDoDragDrop(
            Some(window(hwnd)),
            &payload,
            None,
            DROPEFFECT_COPY | DROPEFFECT_LINK,
        )?;
    }
    Ok(true)
}
