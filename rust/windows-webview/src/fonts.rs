//! Font discovery for the local desktop UI. No file paths are accepted.
use std::{collections::BTreeSet, ptr::null_mut};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateFontIndirectW, DEFAULT_CHARSET, DeleteDC, DeleteObject,
    EnumFontFamiliesExW, FW_NORMAL, GetDC, GetFontData, GetTextFaceW, HDC, LOGFONTW, ReleaseDC,
    SelectObject, TEXTMETRICW,
};

unsafe extern "system" fn collect_family(
    font: *const LOGFONTW,
    _: *const TEXTMETRICW,
    _: u32,
    context: isize,
) -> i32 {
    // EnumFontFamiliesExW calls us synchronously with a LOGFONTW prefix.
    let face = unsafe { &(*font).lfFaceName };
    let len = face.iter().position(|&c| c == 0).unwrap_or(face.len());
    // @-prefixed GDI faces are vertical aliases of East Asian fonts.
    if len > 0 && face[0] != b'@' as u16 {
        let names = unsafe { &mut *(context as *mut BTreeSet<String>) };
        names.insert(String::from_utf16_lossy(&face[..len]));
    }
    1
}

pub fn families() -> Vec<String> {
    let mut names = BTreeSet::<String>::new();
    let query = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        ..Default::default()
    };
    unsafe {
        let dc = GetDC(null_mut());
        if !dc.is_null() {
            EnumFontFamiliesExW(dc, &query, Some(collect_family), (&raw mut names) as isize, 0);
            ReleaseDC(null_mut(), dc);
        }
    }
    names.into_iter().collect()
}

/// The xterm ligature parser needs the selected face's OpenType tables.
/// Resolve a family via GDI, never a renderer-supplied filesystem path.
pub fn ligature_font(family: &str) -> Vec<u8> {
    let mut query = LOGFONTW {
        lfCharSet: DEFAULT_CHARSET,
        lfWeight: FW_NORMAL as i32,
        ..Default::default()
    };
    if family.is_empty()
        || family.contains(['\0', '/', '\\', ':'])
        || family.starts_with('@')
        || family.encode_utf16().count() >= query.lfFaceName.len()
    {
        return Vec::new();
    }
    for (slot, unit) in query.lfFaceName.iter_mut().zip(family.encode_utf16()) {
        *slot = unit;
    }
    // Use a private memory DC. GDI substitutes missing faces, so check
    // the selected name before returning bytes for any candidate.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        if dc.is_null() {
            return Vec::new();
        }
        let font = CreateFontIndirectW(&query);
        let mut bytes = Vec::new();
        if !font.is_null() {
            let previous = SelectObject(dc, font);
            if !previous.is_null() {
                bytes = selected_face_data(dc, family);
                SelectObject(dc, previous);
            }
            DeleteObject(font);
        }
        DeleteDC(dc);
        bytes
    }
}

// SAFETY: the caller owns the memory DC and has selected the requested font.
unsafe fn selected_face_data(dc: HDC, family: &str) -> Vec<u8> {
    let mut name = [0u16; 32];
    if unsafe { GetTextFaceW(dc, name.len() as i32, name.as_mut_ptr()) } <= 0 {
        return Vec::new();
    }
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    if !String::from_utf16_lossy(&name[..len]).eq_ignore_ascii_case(family) {
        return Vec::new();
    }
    let size = unsafe { GetFontData(dc, 0, 0, null_mut(), 0) };
    // Reject GDI_ERROR and large collections. The addon has built-in
    // fallback sequences for unsupported fonts.
    if !(1..=16 * 1024 * 1024).contains(&size) {
        return Vec::new();
    }
    let mut bytes = vec![0u8; size as usize];
    if unsafe { GetFontData(dc, 0, 0, bytes.as_mut_ptr().cast(), size) } != size {
        return Vec::new();
    }
    bytes
}
