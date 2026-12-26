use std::ffi::c_void;
use std::io;
use std::ptr::NonNull;
use std::time::Duration;

mod cadence;
pub use cadence::{PresentationCadence, PresentationSample};

unsafe extern "C" {
    fn df_video_open(
        hwnd: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        hardware: i32,
    ) -> *mut c_void;
    fn df_video_submit(
        video: *mut c_void,
        data: *const u8,
        size: u32,
        width: u32,
        height: u32,
        top_inset: u32,
        color_hint: u32,
        timing: *mut SubmissionTiming,
    ) -> i32;
    fn df_video_finish(video: *mut c_void, width: u32, height: u32, top_inset: u32) -> i32;
    fn df_video_is_black(video: *mut c_void) -> i32;
    fn df_video_hardware(video: *mut c_void) -> i32;
    fn df_video_configure(video: *mut c_void, scaling: u32, gaming: i32);
    fn df_video_snapshot(video: *mut c_void, pixels: *mut u8, width: u32, height: u32) -> i32;
    fn df_video_presented_size(video: *const c_void, width: *mut u32, height: *mut u32);
    fn df_video_presentation_counts(video: *const c_void, counts: *mut PresentationCounts);
    fn df_video_adapter_id(video: *const c_void) -> u32;
    fn df_video_wait_gpu(video: *mut c_void, timeout_ms: u32) -> i32;
    #[cfg(test)]
    fn df_video_formats(width: u32, height: u32) -> i32;
    fn df_video_display_capabilities(
        hwnd: *mut c_void,
        width: u32,
        height: u32,
    ) -> NativeDisplayCapabilities;
    fn df_video_reset(video: *mut c_void);
    fn df_video_close(video: *mut c_void);
}

#[derive(Clone, Copy, Debug, Default, serde::Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
pub enum Scaling {
    #[default]
    Fit,
    Original,
    Stretch,
}

pub struct Video(NonNull<c_void>);

/// Optional per-access-unit wall times, summed across all output pictures.
/// These include driver waits, without forcing the GPU to synchronize.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SubmissionTiming {
    pub send_ns: u64,
    pub receive_ns: u64,
    pub render_ns: u64,
    pub present_ns: u64,
}

/// Totals for the lifetime of a decoder, including across decoder resets.
/// Use differences between samples to measure rates without a GPU stall.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct PresentationCounts {
    /// Decoded pictures, even while a zero-area viewport suppresses drawing.
    pub decoded: u64,
    /// Pictures decoded by D3D11VA, independently of the conversion path.
    pub hardware_decoded: u64,
    /// Frames presented using the D3D11 video processor.
    pub direct_gpu: u64,
    /// Frames presented using CPU color conversion and upload.
    pub cpu_converted: u64,
    /// DXGI reported an occluded surface instead of accepting a frame.
    pub occluded: u64,
}

impl PresentationCounts {
    /// Swap-chain submissions. The compositor can still drop or repeat them.
    pub fn presented(self) -> u64 {
        self.direct_gpu + self.cpu_converted
    }
}

#[repr(C)]
struct NativeDisplayCapabilities {
    sdr_formats: i32,
    sdr_444_formats: i32,
    hdr10_formats: i32,
    hdr_active: i32,
}

#[derive(Clone, Copy, Debug)]
pub struct DisplayCapabilities {
    pub sdr_formats: i32,
    pub sdr_444_formats: i32,
    pub hdr10_formats: i32,
    pub hdr_active: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct FrameColor {
    pub hdr_active: bool,
    /// Color space (0 Rec.601, 1 Rec.709, 2 Rec.2020).
    pub color_space: u8,
}

impl Default for FrameColor {
    fn default() -> Self {
        Self {
            hdr_active: false,
            color_space: 1,
        }
    }
}

#[cfg(test)]
fn supported_formats(width: u32, height: u32) -> i32 {
    unsafe { df_video_formats(width, height) }
}

/// Probe the adapter and output nearest to the supplied window.
///
/// # Safety
/// `hwnd` must identify a live window in the calling process.
pub unsafe fn display_capabilities(
    hwnd: *mut c_void,
    width: u32,
    height: u32,
) -> DisplayCapabilities {
    let capabilities = unsafe { df_video_display_capabilities(hwnd, width, height) };
    DisplayCapabilities {
        sdr_formats: capabilities.sdr_formats,
        sdr_444_formats: capabilities.sdr_444_formats,
        hdr10_formats: capabilities.hdr10_formats,
        hdr_active: capabilities.hdr_active != 0,
    }
}

impl Video {
    pub fn configure(&mut self, scaling: Scaling, gaming: bool) {
        let mode = match scaling {
            Scaling::Fit => 0,
            Scaling::Original => 1,
            Scaling::Stretch => 2,
        };
        unsafe { df_video_configure(self.0.as_ptr(), mode, i32::from(gaming)) };
    }

    pub fn is_black(&mut self) -> bool {
        unsafe { df_video_is_black(self.0.as_ptr()) == 1 }
    }

    pub fn snapshot(&mut self) -> io::Result<(u32, u32, Vec<u8>)> {
        let Some((width, height)) = self
            .presented_size()
            .filter(|&(w, h)| w > 0 && h > 0 && w <= 8192 && h <= 8192)
        else {
            return Err(io::Error::other("尚未收到可截图的画面。"));
        };
        let length = width as usize * height as usize * 4;
        // FFmpeg's SIMD converters may access a few extra bytes at the tail.
        let mut pixels = vec![0; length + 64];
        if unsafe { df_video_snapshot(self.0.as_ptr(), pixels.as_mut_ptr(), width, height) } == 0 {
            return Err(io::Error::other("读取远程画面失败。"));
        }
        pixels.truncate(length);
        Ok((width, height, pixels))
    }

    /// # Safety
    /// The HWND must belong to this process and remain valid until the decoder is dropped.
    pub unsafe fn open(
        hwnd: *mut c_void,
        width: u32,
        height: u32,
        format: u32,
        hardware: bool,
    ) -> io::Result<Self> {
        let ptr = unsafe { df_video_open(hwnd, width, height, format, i32::from(hardware)) };
        NonNull::new(ptr)
            .map(Self)
            .ok_or_else(|| io::Error::other("无法初始化 D3D11 视频设备或解码器"))
    }

    #[cfg(test)]
    fn submit(&mut self, data: &[u8], width: u32, height: u32, top_inset: u32) -> io::Result<u32> {
        self.submit_with_color(data, width, height, top_inset, FrameColor::default())
    }

    /// Returns the number of decoded pictures retained, including when drawing
    /// is suspended. See [Self::presentation_counts] for rendering totals.
    pub fn submit_with_color(
        &mut self,
        data: &[u8],
        width: u32,
        height: u32,
        top_inset: u32,
        color: FrameColor,
    ) -> io::Result<u32> {
        self.submit_with_timing(data, width, height, top_inset, color, None)
    }

    /// Like [Self::submit_with_color], overwriting the supplied counters for
    /// this one submission. No stage clocks are read for ordinary playback.
    pub fn submit_with_timing(
        &mut self,
        data: &[u8],
        width: u32,
        height: u32,
        top_inset: u32,
        color: FrameColor,
        timing: Option<&mut SubmissionTiming>,
    ) -> io::Result<u32> {
        let size = u32::try_from(data.len()).map_err(io::Error::other)?;
        let color_hint = u32::from(color.hdr_active) | (u32::from(color.color_space == 0) << 1);
        let result = unsafe {
            df_video_submit(
                self.0.as_ptr(),
                data.as_ptr(),
                size,
                width,
                height,
                top_inset,
                color_hint,
                timing.map_or(std::ptr::null_mut(), std::ptr::from_mut),
            )
        };
        Self::check_submission(result)
    }

    /// Submit end of stream to drain any pictures held for reordering.
    /// Call [Self::reset] before sending further access units.
    pub fn finish(&mut self, width: u32, height: u32, top_inset: u32) -> io::Result<u32> {
        let result = unsafe { df_video_finish(self.0.as_ptr(), width, height, top_inset) };
        Self::check_submission(result)
    }

    fn check_submission(result: i32) -> io::Result<u32> {
        match result {
            -5 => Err(io::Error::other(
                "当前窗口所在显示器未启用 HDR10，请使用 SDR 重新连接",
            )),
            -6 => Err(io::Error::other("当前解码或显示路径不支持该画面的色彩格式")),
            _ => u32::try_from(result)
                .map_err(|_| io::Error::other(format!("视频解码或呈现出错 ({result})"))),
        }
    }

    pub fn hardware(&self) -> bool {
        unsafe { df_video_hardware(self.0.as_ptr()) != 0 }
    }

    pub fn presentation_counts(&self) -> PresentationCounts {
        let mut counts = PresentationCounts::default();
        unsafe { df_video_presentation_counts(self.0.as_ptr(), &mut counts) };
        counts
    }

    /// PCI vendor ID and device ID packed into the high and low halves.
    pub fn adapter_id(&self) -> Option<u32> {
        let id = unsafe { df_video_adapter_id(self.0.as_ptr()) };
        (id != 0).then_some(id)
    }

    /// Wait for submitted GPU work. Use at measurement boundaries only.
    /// Completion does not establish that a frame reached the physical display.
    pub fn wait_gpu(&mut self, timeout: Duration) -> io::Result<()> {
        let timeout_ms = u32::try_from(timeout.as_millis()).unwrap_or(u32::MAX);
        match unsafe { df_video_wait_gpu(self.0.as_ptr(), timeout_ms) } {
            0 => Ok(()),
            -2 => Err(io::ErrorKind::TimedOut.into()),
            _ => Err(io::Error::other("D3D11 completion query failed")),
        }
    }

    pub fn presented_size(&self) -> Option<(u32, u32)> {
        let (mut width, mut height) = (0, 0);
        unsafe { df_video_presented_size(self.0.as_ptr(), &mut width, &mut height) };
        (width > 0 && height > 0).then_some((width, height))
    }

    pub fn reset(&mut self) {
        unsafe { df_video_reset(self.0.as_ptr()) }
    }
}

impl Drop for Video {
    fn drop(&mut self) {
        unsafe { df_video_close(self.0.as_ptr()) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, WS_OVERLAPPEDWINDOW,
    };

    #[test]
    #[ignore = "requires a Windows desktop and a H.264 sample with access unit delimiters"]
    fn presents_h264_with_d3d11va_on_this_machine() {
        let stream = fixture("DESKFERRY_H264_FIXTURE");
        present("H.264", 1, annex_b_units(&stream, &[0, 0, 0, 1, 9]));
    }

    #[test]
    #[ignore = "requires a Windows VM without D3D11 acceleration and a 320x240 H.264 test pattern"]
    fn presents_h264_without_a_hardware_device() {
        let stream = fixture("DESKFERRY_H264_FIXTURE");
        let units = annex_b_units(&stream, &[0, 0, 0, 1, 9]);
        let hwnd = test_window();
        let result = (|| -> io::Result<_> {
            // Request acceleration as a normal client would, including after a resize.
            let mut video = unsafe { Video::open(hwnd.cast(), 320, 240, 1, true) }?;
            for (i, unit) in units.iter().enumerate() {
                let (w, h) = if i < units.len() / 2 {
                    (320, 240)
                } else {
                    (640, 360)
                };
                video.submit(unit, w, h, 0)?;
            }
            video.finish(640, 360, 0)?;
            Ok((
                video.presentation_counts(),
                video.hardware(),
                video.is_black(),
            ))
        })();
        unsafe { DestroyWindow(hwnd) };
        let (counts, hardware, black) = result.expect("software video presentation");
        assert!(counts.decoded >= 5 && !black);
        assert!(!hardware);
        assert_eq!(counts.hardware_decoded, 0);
        assert_eq!(counts.direct_gpu, 0);
        assert_eq!(counts.cpu_converted, counts.decoded);
    }

    #[test]
    #[ignore = "requires generated black and color H.264 fixtures"]
    fn black_probe_tracks_decoded_pixels_on_cpu_and_gpu() {
        for hardware in [false, true] {
            let hwnd = test_window_size(960, 540);
            let mut decoder = unsafe { Video::open(hwnd.cast(), 320, 240, 1, hardware) }.unwrap();
            assert!(!decoder.is_black());
            for (name, black) in [
                ("TERNDOCK_BLACK_FIXTURE", true),
                ("DESKFERRY_H264_FIXTURE", false),
            ] {
                let stream = fixture(name);
                for unit in annex_b_units(&stream, &[0, 0, 0, 1, 9]) {
                    decoder.submit(unit, 960, 540, 0).unwrap();
                }
                assert_eq!(decoder.is_black(), black);
                assert_eq!(decoder.hardware(), hardware);
            }
            drop(decoder);
            unsafe { DestroyWindow(hwnd) };
        }
    }

    #[test]
    #[ignore = "requires Windows and a generated H.264 test pattern"]
    fn snapshots_keep_source_resolution_for_each_scale_and_decode_path() {
        let stream = fixture("DESKFERRY_H264_FIXTURE");
        for hardware in [false, true] {
            let hwnd = test_window_size(960, 540);
            let mut decoder = unsafe { Video::open(hwnd.cast(), 320, 240, 1, hardware) }.unwrap();
            assert!(decoder.snapshot().is_err());
            // With no drawable area the player must still decode each frame.
            // Otherwise a minimized TD serves stale pictures to the supervisor.
            let mut first = None;
            for unit in annex_b_units(&stream, &[0, 0, 0, 1, 9]) {
                if decoder.submit(unit, 0, 0, 0).unwrap() > 0 && first.is_none() {
                    first = Some(decoder.snapshot().unwrap().2);
                }
            }
            let (w, h, latest) = decoder.snapshot().unwrap();
            let counts = decoder.presentation_counts();
            assert!(counts.decoded > 0);
            assert_eq!(counts.presented(), 0);
            assert_eq!(
                counts.hardware_decoded,
                if hardware { counts.decoded } else { 0 }
            );
            assert_eq!((w, h), (320, 240));
            assert!(
                first.unwrap() != latest,
                "minimized video must keep updating"
            );
            for mode in [Scaling::Fit, Scaling::Original, Scaling::Stretch] {
                decoder.configure(mode, mode == Scaling::Stretch);
                for unit in annex_b_units(&stream, &[0, 0, 0, 1, 9]) {
                    decoder.submit(unit, 960, 540, 0).unwrap();
                }
                let (w, h, rgba) = decoder.snapshot().unwrap();
                assert_eq!((w, h, rgba.len()), (320, 240, 320 * 240 * 4));
                assert!(
                    rgba.as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[0] > 200 && pixel[3] == 255)
                );
                assert!(
                    rgba.as_chunks::<4>()
                        .0
                        .iter()
                        .any(|pixel| pixel[2] > 200 && pixel[3] == 255)
                );
                assert_eq!(decoder.hardware(), hardware);
            }
            drop(decoder);
            unsafe { DestroyWindow(hwnd) };
        }
    }

    #[test]
    #[ignore = "requires a Windows desktop and an HEVC sample with access unit delimiters"]
    fn presents_hevc_with_d3d11va_on_this_machine() {
        let stream = fixture("DESKFERRY_HEVC_FIXTURE");
        present("HEVC", 0x100, annex_b_units(&stream, &[0, 0, 0, 1, 0x46]));
    }

    #[test]
    #[ignore = "requires a Windows desktop and an AV1 IVF sample"]
    fn presents_av1_with_d3d11va_on_this_machine() {
        let stream = fixture("DESKFERRY_AV1_FIXTURE");
        present("AV1", 0x1000, ivf_units(&stream));
    }

    #[test]
    #[ignore = "requires a Windows desktop and a HEVC 4:4:4 fixture"]
    fn presents_sdr_hevc_444() {
        let stream = fixture("DESKFERRY_HEVC_444_FIXTURE");
        present_sdr_444("HEVC", 0x0400, annex_b_units(&stream, &[0, 0, 0, 1, 0x46]));
    }

    #[test]
    #[ignore = "requires a Windows desktop and an H.264 4:4:4 fixture"]
    fn presents_sdr_h264_444() {
        let stream = fixture("DESKFERRY_H264_444_FIXTURE");
        present_sdr_444("H.264", 0x0004, annex_b_units(&stream, &[0, 0, 0, 1, 9]));
    }

    #[test]
    #[ignore = "requires a Windows desktop and an AV1 4:4:4 fixture"]
    fn presents_sdr_av1_444() {
        let stream = fixture("DESKFERRY_AV1_444_FIXTURE");
        present_sdr_444("AV1", 0x4000, ivf_units(&stream));
    }

    fn present_sdr_444(name: &str, format: u32, units: Vec<&[u8]>) {
        let hwnd = test_window();
        let outcome = (|| -> io::Result<(u32, bool)> {
            let caps = unsafe { display_capabilities(hwnd.cast(), 320, 240) };
            assert_ne!(caps.sdr_444_formats & (format as i32), 0);
            let mut decoder = unsafe { Video::open(hwnd.cast(), 320, 240, format, true) }?;
            let mut displayed = 0;
            for frame in units {
                displayed += decoder.submit(frame, 320, 240, 0)?;
            }
            Ok((displayed, decoder.hardware()))
        })();
        unsafe { DestroyWindow(hwnd) };
        let (displayed, hardware) = outcome.expect("SDR 4:4:4 presentation");
        assert!(displayed >= 5, "presented {displayed} frames");
        assert!(
            !hardware,
            "4:4:4 must bypass the 4:2:0-only D3D11VA decoder"
        );
        println!("Presented {displayed} SDR {name} 4:4:4 frames through the GPU swap chain");
    }

    #[test]
    #[ignore = "requires a Windows desktop and a PQ HEVC Main10 fixture"]
    fn presents_hdr10_or_rejects_pq_on_the_current_output() {
        let stream = fixture("DESKFERRY_HEVC_HDR10_FIXTURE");
        let hwnd = test_window();
        let outcome = (|| -> io::Result<()> {
            let caps = unsafe { display_capabilities(hwnd.cast(), 320, 240) };
            let hdr_hardware = caps.hdr10_formats & 0x0200 != 0;
            let mut decoder = unsafe { Video::open(hwnd.cast(), 320, 240, 0x0200, hdr_hardware) }?;
            let mut presented = 0;
            for frame in annex_b_units(&stream, &[0, 0, 0, 1, 0x46]) {
                match decoder.submit(frame, 320, 240, 0) {
                    Ok(frames) => presented += frames,
                    Err(error) if !hdr_hardware => {
                        let message = error.to_string();
                        assert!(message.contains("HDR") || message.contains("色彩"));
                        assert_eq!(presented, 0);
                        println!(
                            "PQ correctly rejected, local display HDR active={}",
                            caps.hdr_active
                        );
                        return Ok(());
                    }
                    Err(error) => return Err(error),
                }
            }
            assert!(hdr_hardware && decoder.hardware());
            assert!(presented >= 5, "presented {presented} HDR10 frames");
            println!("Presented {presented} HDR10 frames on a verified HDR10 output");
            Ok(())
        })();
        unsafe { DestroyWindow(hwnd) };
        outcome.expect("HDR10 presentation or explicit SDR output rejection");
    }

    #[test]
    #[ignore = "requires a hidden Windows desktop HWND and a short 4K HEVC fixture"]
    fn measures_4k_hevc_hardware_presentation_throughput() {
        let stream = fixture("DESKFERRY_HEVC_4K_FIXTURE");
        let units = annex_b_units(&stream, &[0, 0, 0, 1, 0x46]);
        assert!(
            (6..=144).contains(&units.len()),
            "expected a fixture no longer than one second at 144 FPS"
        );
        let hwnd = test_window_size(3840, 2160);
        let outcome = (|| -> io::Result<()> {
            let mut decoder = unsafe { Video::open(hwnd.cast(), 3840, 2160, 0x0100, true) }?;
            let started = std::time::Instant::now();
            let mut presented = 0;
            for unit in &units {
                presented += decoder.submit(unit, 3840, 2160, 0)?;
            }
            let submitted = started.elapsed();
            decoder.wait_gpu(Duration::from_secs(5))?;
            let completed = started.elapsed();
            let counts = decoder.presentation_counts();
            let (gpu, cpu, hardware) = (
                counts.direct_gpu,
                counts.cpu_converted,
                counts.hardware_decoded,
            );
            let adapter_id = decoder.adapter_id().unwrap_or_default();
            assert!(decoder.hardware());
            assert_eq!(presented as usize, units.len());
            assert_eq!(gpu + cpu, u64::from(presented));
            assert_eq!(hardware, u64::from(presented));
            println!(
                "hidden HWND 3840x2160, {presented} HEVC frames, adapter={adapter_id:08x}, \
                 hardware_decode={hardware}, direct_gpu={gpu}, cpu_conversion={cpu}, \
                 submit_ms={:.1}, gpu_completed_ms={:.1}, completed_frames_per_sec={:.1}",
                submitted.as_secs_f64() * 1000.0,
                completed.as_secs_f64() * 1000.0,
                f64::from(presented) / completed.as_secs_f64(),
            );
            Ok(())
        })();
        unsafe { DestroyWindow(hwnd) };
        outcome.expect("4K hardware decode, render, and GPU fence");
    }

    fn fixture(name: &str) -> Vec<u8> {
        let fixture = std::env::var_os(name).unwrap_or_else(|| panic!("set {name}"));
        std::fs::read(fixture).expect("read fixture")
    }

    fn annex_b_units<'a>(stream: &'a [u8], aud: &[u8]) -> Vec<&'a [u8]> {
        let mut starts = stream
            .windows(aud.len())
            .enumerate()
            .filter_map(|(i, n)| (n == aud).then_some(i))
            .collect::<Vec<_>>();
        assert!(
            starts.len() >= 6,
            "expected one Annex B access unit delimiter for each frame"
        );
        starts.push(stream.len());
        starts
            .windows(2)
            .map(|frame| &stream[frame[0]..frame[1]])
            .collect()
    }

    fn ivf_units(stream: &[u8]) -> Vec<&[u8]> {
        assert_eq!(&stream[..4], b"DKIF");
        let mut rest = &stream[usize::from(u16::from_le_bytes([stream[6], stream[7]]))..];
        let mut units = Vec::new();
        while rest.len() >= 12 {
            let size = u32::from_le_bytes(rest[..4].try_into().expect("frame length")) as usize;
            let (unit, next) = rest[12..].split_at(size);
            units.push(unit);
            rest = next;
        }
        units
    }

    fn present(name: &str, format: u32, units: Vec<&[u8]>) {
        let available = supported_formats(320, 240);
        assert_ne!(
            available & (format as i32),
            0,
            "{name} capability missing ({available:#x})"
        );
        let hwnd = test_window();
        let outcome = (|| -> io::Result<(u32, bool)> {
            let mut decoder = unsafe { Video::open(hwnd.cast(), 320, 240, format, true) }?;
            let mut displayed = 0;
            for frame in units {
                displayed += decoder.submit(frame, 320, 240, 32)?;
            }
            displayed += decoder.finish(320, 240, 32)?;
            let counts = decoder.presentation_counts();
            assert_eq!(counts.decoded, u64::from(displayed));
            assert_eq!(counts.hardware_decoded, counts.decoded);
            assert_eq!(counts.presented(), counts.decoded);
            Ok((displayed, decoder.hardware()))
        })();
        unsafe { DestroyWindow(hwnd) };
        let (displayed, hardware) = outcome.expect("video decode and presentation");
        assert!(displayed >= 5, "presented {displayed} frames");
        assert!(hardware, "D3D11VA did not supply the decoded video frame");
        println!("Presented {displayed} {name} frames with hardware decoding");
    }

    fn test_window() -> windows_sys::Win32::Foundation::HWND {
        test_window_size(320, 240)
    }

    fn test_window_size(width: i32, height: i32) -> windows_sys::Win32::Foundation::HWND {
        let class = "STATIC\0".encode_utf16().collect::<Vec<_>>();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                null(),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                width,
                height,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null(), "could not create test HWND");
        hwnd
    }
}
