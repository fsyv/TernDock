use std::ffi::c_void;
use std::path::PathBuf;

use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::IDataObject;
use windows::Win32::System::Ole::{
    DROPEFFECT_COPY, DROPEFFECT_LINK, OleInitialize, OleUninitialize,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::{BHID_DataObject, SHCreateShellItemArrayFromIDLists, SHDoDragDrop};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
use windows::core::Result;

use crate::desktop::ItemId;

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

fn data_object(items: &[ItemId]) -> Result<IDataObject> {
    let item_ids: Vec<_> = items.iter().map(ItemId::as_ptr).collect();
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
