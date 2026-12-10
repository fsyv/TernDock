use std::{ffi::c_void, io, mem::size_of, slice};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HDC, HGDIOBJ, ReleaseDC, SRCCOPY,
    SelectObject,
};

struct DesktopDc(HDC);
impl Drop for DesktopDc {
    fn drop(&mut self) {
        // SAFETY: The desktop DC belongs to this thread and was acquired by GetDC.
        unsafe { ReleaseDC(None, self.0) };
    }
}

struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: This DC was created by CreateCompatibleDC and is owned here.
        unsafe { DeleteDC(self.0) }.ok().ok();
    }
}

struct Bitmap(HGDIOBJ);
impl Drop for Bitmap {
    fn drop(&mut self) {
        // SAFETY: The bitmap is owned here and the DC no longer selects it.
        unsafe { DeleteObject(self.0) }.ok().ok();
    }
}

pub fn grayscale(x: i32, y: i32, width: u32, height: u32) -> io::Result<Vec<u8>> {
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels > 40_000_000 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Unsupported monitor size",
        ));
    }
    let pixel_count = pixels as usize;
    let width = width as i32;
    let height = height as i32;
    let descriptor = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: All GDI objects and their DIB storage are acquired, used and dropped on
    // this thread. Source coordinates come from the desktop's monitor enumeration.
    unsafe {
        let desktop = GetDC(None);
        if desktop.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        let desktop = DesktopDc(desktop);
        let memory = CreateCompatibleDC(Some(desktop.0));
        if memory.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        let memory = MemoryDc(memory);
        let mut data = std::ptr::null_mut::<c_void>();
        let bitmap = Bitmap(
            CreateDIBSection(
                Some(desktop.0),
                &descriptor,
                DIB_RGB_COLORS,
                &mut data,
                None,
                0,
            )
            .map_err(io::Error::other)?
            .into(),
        );
        if data.is_null() {
            return Err(io::Error::other("Desktop bitmap has no storage"));
        }
        let previous = SelectObject(memory.0, bitmap.0);
        if previous.is_invalid() {
            return Err(io::Error::last_os_error());
        }
        let result = BitBlt(
            memory.0,
            0,
            0,
            width,
            height,
            Some(desktop.0),
            x,
            y,
            SRCCOPY | CAPTUREBLT,
        )
        .and_then(|()| GdiFlush().ok());
        SelectObject(memory.0, previous);
        result.map_err(io::Error::other)?;
        // The top-down 32-bit DIB has exactly four contiguous bytes per pixel.
        let bgra = slice::from_raw_parts(data.cast::<u8>(), pixel_count * 4);
        Ok(bgra
            .as_chunks::<4>()
            .0
            .iter()
            .map(|[b, g, r, _]| {
                ((u16::from(*r) * 77 + u16::from(*g) * 150 + u16::from(*b) * 29) >> 8) as u8
            })
            .collect())
    }
}
