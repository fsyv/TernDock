//! Foreground microphone meter. One worker owns the session, including teardown.
use std::{ffi::c_void, ptr::NonNull};

unsafe extern "C" {
    fn td_meter_access(request: bool) -> i32;
    fn td_meter_open(name: *mut u8, capacity: usize) -> *mut c_void;
    fn td_meter_level(handle: *mut c_void) -> i32;
    fn td_meter_close(handle: *mut c_void);
}

/// The UI must call with request=true only from an explicit microphone action.
/// None means the system has not received an answer yet.
pub fn access(request: bool) -> Option<bool> {
    match unsafe { td_meter_access(request) } {
        1 => Some(true),
        0 => None,
        _ => Some(false),
    }
}

pub struct Meter {
    raw: NonNull<c_void>,
    name: String,
}

impl Meter {
    pub fn open() -> Option<Self> {
        let mut buf = [0u8; 512];
        // The native layer writes at most buf.len() bytes and retains only
        // the capture session. It does not keep a pointer to the name buffer.
        let raw = NonNull::new(unsafe { td_meter_open(buf.as_mut_ptr(), buf.len()) })?;
        let end = buf.iter().position(|&byte| byte == 0).unwrap_or(buf.len());
        Some(Self {
            raw,
            name: String::from_utf8_lossy(&buf[..end]).into_owned(),
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn level(&self) -> Option<u8> {
        let level = unsafe { td_meter_level(self.raw.as_ptr()) };
        (0..=100).contains(&level).then_some(level as u8)
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        // Release exactly the retained reference returned by td_meter_open.
        unsafe { td_meter_close(self.raw.as_ptr()) }
    }
}
