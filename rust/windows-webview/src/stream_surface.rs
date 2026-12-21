use std::io;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::{
    Foundation::{GetLastError, HWND, POINT, RECT, SetLastError},
    Graphics::Gdi::{
        CombineRgn, CreateRectRgn, CreateRoundRectRgn, DeleteObject, RGN_DIFF, ScreenToClient,
        SetWindowRgn,
    },
    UI::WindowsAndMessaging::{
        GA_ROOT, GWL_STYLE, GetAncestor, GetClientRect, GetCursorPos, GetForegroundWindow,
        GetParent, GetWindowLongPtrW, WindowFromPoint,
        GetWindowThreadProcessId, HWND_TOP, IsIconic, IsWindowVisible, SW_HIDE, SWP_FRAMECHANGED,
        SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_SHOWWINDOW, SetParent, SetWindowLongPtrW, SetWindowPos,
        ShowWindowAsync, WS_CAPTION, WS_CHILD, WS_CLIPSIBLINGS, WS_POPUP, WS_THICKFRAME,
    },
};

#[derive(Clone, Copy)]
pub struct Surface {
    handle: isize,
    pid: u32,
}

impl Surface {
    pub fn new(handle: isize, pid: u32) -> io::Result<Self> {
        let surface = Self { handle, pid };
        surface.checked()?;
        Ok(surface)
    }

    fn checked(self) -> io::Result<HWND> {
        let window = self.handle as HWND;
        let mut actual = 0;
        unsafe { GetWindowThreadProcessId(window, &mut actual) };
        if actual == 0 || actual != self.pid {
            return Err(io::Error::other("串流窗口已关闭"));
        }
        Ok(window)
    }

    pub fn hide(self) {
        if let Ok(window) = self.checked() {
            unsafe { ShowWindowAsync(window, SW_HIDE) };
        }
    }

    /// Captured mouse messages keep going to the original player. Resolve
    /// the actual topmost target below the pointer, respecting WebView holes
    /// and unrelated windows, in the receiving player's physical pixels.
    pub fn drag_hit(self, parent: isize) -> Option<[i32; 4]> {
        let window = self.checked().ok()?;
        if !self.window_activity(parent).0 { return None; }
        let mut point = POINT { x:0, y:0 };
        let mut rect = RECT { left:0, top:0, right:0, bottom:0 };
        // SAFETY: all output pointers refer to local stack values. The owned
        // PID and root are checked again after resolving the target.
        unsafe {
            if GetCursorPos(&mut point) == 0 || WindowFromPoint(point) != window
                || IsWindowEnabled(window) == 0 || IsWindowEnabled(parent as HWND) == 0
                || ScreenToClient(window,&mut point) == 0 || GetClientRect(window,&mut rect) == 0
                || GetParent(window) != parent as HWND || self.checked().ok()? != window {
                return None;
            }
        }
        Some([point.x,point.y,rect.right,rect.bottom])
    }

    /// A click on the embedded player moves keyboard focus out of WebView2.
    /// Activity belongs to the exact TD root, including after a detach.
    pub fn window_activity(self, parent: isize) -> (bool, bool) {
        let Ok(window) = self.checked() else {
            return (false, false);
        };
        // SAFETY: Only read window state, without dereferencing either HWND.
        unsafe {
            let root = GetAncestor(window, GA_ROOT);
            let visible = !root.is_null()
                && root as isize == parent
                && IsIconic(root) == 0
                && IsWindowVisible(window) != 0;
            let active = visible
                && GetForegroundWindow() == root
                && IsWindowEnabled(root) != 0
                && IsWindowEnabled(window) != 0;
            (visible, active)
        }
    }

    pub fn place(
        self,
        parent: isize,
        bounds: [i32; 4],
        cutouts: &[[i32; 5]],
        visible: bool,
    ) -> io::Result<()> {
        let window = self.checked()?;
        let parent = parent as HWND;
        let [x, y, width, height] = bounds;
        unsafe {
            if GetParent(window) != parent {
                let style = GetWindowLongPtrW(window, GWL_STYLE) as u32;
                let child =
                    (style & !(WS_POPUP | WS_CAPTION | WS_THICKFRAME)) | WS_CHILD | WS_CLIPSIBLINGS;
                SetLastError(0);
                if SetWindowLongPtrW(window, GWL_STYLE, child as isize) == 0 && GetLastError() != 0
                {
                    return Err(io::Error::last_os_error());
                }
                SetLastError(0);
                if SetParent(window, parent).is_null() && GetLastError() != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            if !visible || width < 1 || height < 1 {
                if width > 0 && height > 0 {
                    if SetWindowPos(
                        window,
                        HWND_TOP,
                        x,
                        y,
                        width,
                        height,
                        SWP_NOACTIVATE | SWP_HIDEWINDOW,
                    ) == 0
                    {
                        return Err(io::Error::last_os_error());
                    }
                } else {
                    self.hide();
                }
                return Ok(());
            }
            let region = CreateRectRgn(0, 0, width, height);
            if region.is_null() {
                return Err(io::Error::last_os_error());
            }
            for &[left, top, w, h, radius] in cutouts {
                if w <= 0 || h <= 0 {
                    continue;
                }
                let (l, t) = (left - x, top - y);
                let diameter = radius.clamp(0, w.min(h) / 2) * 2;
                let hole = if diameter > 0 {
                    // GDI shrinks the right and bottom edges of a rounded region by one.
                    CreateRoundRectRgn(l, t, l + w + 1, t + h + 1, diameter, diameter)
                } else {
                    CreateRectRgn(l, t, l + w, t + h)
                };
                if hole.is_null() || CombineRgn(region, region, hole, RGN_DIFF) == 0 {
                    DeleteObject(hole);
                    DeleteObject(region);
                    return Err(io::Error::other("串流区域裁剪失败"));
                }
                DeleteObject(hole);
            }
            if SetWindowRgn(window, region, 1) == 0 {
                DeleteObject(region);
                return Err(io::Error::last_os_error());
            }
            if SetWindowPos(
                window,
                HWND_TOP,
                x,
                y,
                width,
                height,
                SWP_FRAMECHANGED | SWP_NOACTIVATE | SWP_SHOWWINDOW,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}
