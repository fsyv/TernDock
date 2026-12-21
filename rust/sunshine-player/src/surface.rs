//! Window, physical-pixel layout and input geometry shared by both transports.
use super::*;

pub(super) fn create(
    events: &ActiveEventLoop,
    monitor_center: Option<[i32; 2]>,
) -> Result<(Window, NonZeroIsize), String> {
    let mut attr = Window::default_attributes()
        .with_title("TernDock")
        .with_class_name("TernDockStream")
        .with_skip_taskbar(true)
        .with_decorations(false)
        .with_visible(false)
        .with_inner_size(winit::dpi::PhysicalSize::new(960, 540));
    if let Some([x, y]) = monitor_center {
        attr = attr.with_position(winit::dpi::PhysicalPosition::new(
            x.saturating_sub(480),
            y.saturating_sub(270),
        ));
    }
    let window = events.create_window(attr).map_err(|err| err.to_string())?;
    window.set_ime_allowed(true);
    let RawWindowHandle::Win32(handle) =
        window.window_handle().map_err(|e| e.to_string())?.as_raw()
    else {
        return Err("无法创建远程桌面窗口。".into());
    };
    Ok((window, handle.hwnd))
}

pub(super) fn video_rect(
    area: winit::dpi::PhysicalSize<u32>,
    (w, h): (u32, u32),
    scaling: Scaling,
) -> Option<VideoRect> {
    let (x, y) = (f64::from(area.width), f64::from(area.height));
    match scaling {
        Scaling::Stretch => VideoRect::new(0.0, 0.0, x, y),
        Scaling::Original if area.width >= w && area.height >= h => VideoRect::new(
            f64::from((area.width - w) / 2),
            f64::from((area.height - h) / 2),
            f64::from(w),
            f64::from(h),
        ),
        _ => VideoRect::fit(x, y, w, h),
    }
}

pub(super) fn scroll(
    input: &InputRouter,
    delta: MouseScrollDelta,
) -> impl Iterator<Item = InputEvent> {
    let (x, y) = match delta {
        MouseScrollDelta::LineDelta(x, y) => (f64::from(x) * 120.0, f64::from(y) * 120.0),
        MouseScrollDelta::PixelDelta(pos) => (pos.x * 3.0, pos.y * 3.0),
    };
    input
        .wheel(y.round() as i16, false)
        .into_iter()
        .chain(input.wheel(x.round() as i16, true))
}

// Use client pixels exactly once. The IME chooses its candidate layout
// and the OS handles crossing monitor edges.
fn ime_area((x, y): (f64, f64), w: u32, h: u32, scale: f64) -> (i32, i32, u32) {
    let row = (20. * scale).round() as u32;
    let height = row.max(1).min(h);
    let right = w.saturating_sub((240. * scale).round() as u32);
    let bottom = h.saturating_sub(height.saturating_mul(2));
    (x.round().clamp(0., right as f64) as i32, (y.round() - height as f64 / 2.).clamp(0., bottom as f64) as i32, height)
}

pub(super) fn position_ime(window: &Window, input: &InputRouter) {
    let Some(pos) = input.ime_position() else { return };
    let size = window.inner_size();
    if size.width == 0 || size.height == 0 { return; }
    let (x, y, height) = ime_area(pos, size.width, size.height, window.scale_factor());
    window.set_ime_cursor_area(winit::dpi::PhysicalPosition::new(x, y), winit::dpi::PhysicalSize::new(1, height));
}

#[test]
fn ime_area_clips_at_dpi_scaled_edges() {
    assert_eq!(ime_area((90., 100.), 1280, 720, 1.5), (90, 85, 30));
    assert_eq!(ime_area((1279., 719.), 1280, 720, 1.5), (920, 660, 30));
    assert_eq!(ime_area((0., 0.), 32, 12, 2.), (0, 0, 12));
}
