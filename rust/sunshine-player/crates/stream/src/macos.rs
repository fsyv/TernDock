//! Safe macOS boundary. A Media instance owns one decoder and audio engine.
//! AppKit resolves the window identity itself, never dereferencing caller input.
mod av1;
use super::macos_audio::Playback;
use std::{ffi::c_void, ptr::NonNull, slice, sync::Mutex, time::Instant};

unsafe extern "C" {
    fn td_order_launcher(closing: isize, source: isize);
    fn td_player_window_menu(parent: isize, opening: bool);
    fn td_screen_mode(parent: isize, mode: *mut u32) -> bool;
    fn td_media_supports_av1() -> bool;
    fn td_media_supports_hevc() -> bool;
    fn td_media_decode_av1(
        media: *mut c_void, config: *const u8, size: usize, width: u32, height: u32,
        packet: *const u8, length: usize, info: *mut u32,
    ) -> i32;
    fn td_media_new() -> *mut c_void;
    fn td_media_metrics(media: *mut c_void, out: *mut u64) -> bool;
    fn td_media_decoded(media: *mut c_void) -> u64;
    fn td_media_submitted(media: *mut c_void) -> u64;
    fn td_media_free(media: *mut c_void);
    fn td_media_window_keys(
        media: *mut c_void,
        escape: bool,
        edit: bool,
        capture: u64,
        context: *mut c_void,
        motion: extern "C" fn(*mut c_void, i16, i16) -> bool,
        send: extern "C" fn(*mut c_void, u8, bool, u8) -> bool,
        destroy: extern "C" fn(*mut c_void),
    );
    fn td_media_drag_hit(media: *mut c_void, parent: isize, hit: *mut i32) -> bool;
    fn td_media_place(
        media: *mut c_void,
        parent: isize,
        rect: *const i32,
        holes: *const i32,
        count: usize,
        scaling: i32,
    );
    fn td_media_is_black(media: *mut c_void) -> bool;
    fn td_media_snapshot(media: *mut c_void, size: *mut usize) -> *mut u8;
    fn td_media_decode(
        media: *mut c_void,
        vps: *const u8,
        nv: usize,
        sps: *const u8,
        ns: usize,
        pps: *const u8,
        np: usize,
        packet: *const u8,
        len: usize,
        hardware: bool,
        info: *mut u32,
    ) -> i32;
    fn td_media_audio_setup(media: *mut c_void, samples: u32) -> bool;
    fn td_media_audio(media: *mut c_void, bytes: *const u8, size: usize, volume: u8) -> i32;
    fn free(memory: *mut c_void);
}

pub fn supports_av1() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| unsafe { td_media_supports_av1() })
}

pub fn supports_hevc() -> bool {
    static SUPPORTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *SUPPORTED.get_or_init(|| unsafe { td_media_supports_hevc() })
}

pub fn screen_mode(window: isize) -> Option<[u32; 3]> {
    let mut mode = [0; 3];
    unsafe { td_screen_mode(window, mode.as_mut_ptr()) }.then_some(mode)
}

/// Resolve the opaque window identity on the AppKit thread only.
pub fn player_window_menu(window: isize, opening: bool) {
    unsafe { td_player_window_menu(window, opening) }
}

/// Only change z-order when the game still owns focus on the same Space.
pub fn order_launcher(closing: isize, source: isize) {
    unsafe { td_order_launcher(closing, source) }
}

pub struct Media {
    raw: NonNull<c_void>,
    video: Mutex<Vec<u8>>,
    audio: Mutex<Playback>,
}

// The decoder and converter are serialized independently. The native object
// locks the last frame and only accesses layers from main-queue blocks.
unsafe impl Send for Media {}
unsafe impl Sync for Media {}

pub enum WindowInput {
    Blur,
    Release,
    Capture(bool),
    CommandTap,
    Motion(i16, i16),
    Escape { down: bool, modifiers: u8 },
    EditChord { vk: u8, shift: bool },
}

pub type WindowKeys = Box<dyn Fn(WindowInput) -> bool + Send + Sync>;

impl Media {
    pub fn new() -> Option<Self> {
        Some(Self {
            raw: NonNull::new(unsafe { td_media_new() })?,
            video: Mutex::default(),
            audio: Mutex::default(),
        })
    }

    pub fn place(&self, parent: isize, rect: [i32; 4], holes: &[[i32; 5]], scaling: &str) {
        let mode = match scaling {
            "stretch" => 1,
            "original" => 2,
            _ => 0,
        };
        unsafe {
            td_media_place(
                self.raw.as_ptr(),
                parent,
                rect.as_ptr(),
                holes.as_ptr().cast(),
                holes.len().min(128),
                mode,
            )
        }
    }

    pub fn hide(&self) {
        self.place(0, [0; 4], &[], "fit");
    }

    /// Escape requires an active input grant. Edit equivalents may also be
    /// armed independently after a window switch, before a new pointer click.
    pub fn set_window_keys(&self, escape: bool, edit: bool, capture: u64, handler: Option<WindowKeys>) {
        extern "C" fn motion(context: *mut c_void, x: i16, y: i16) -> bool {
            let send = unsafe { &*context.cast::<WindowKeys>() };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| send(WindowInput::Motion(x, y)))).unwrap_or(false)
        }
        extern "C" fn send(context: *mut c_void, key: u8, down: bool, modifiers: u8) -> bool {
            // TDWindowKeys retains the boxed callback throughout this call.
            let send = unsafe { &*context.cast::<WindowKeys>() };
            let event = match key {
                0 => WindowInput::Blur,
                1 => WindowInput::Release,
                2 => WindowInput::Capture(down),
                3 => WindowInput::CommandTap,
                27 => WindowInput::Escape { down, modifiers },
                vk => WindowInput::EditChord { vk, shift: modifiers == 1 },
            };
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| send(event))).unwrap_or(false)
        }
        extern "C" fn destroy(context: *mut c_void) {
            // The native holder calls this once, only for non-null contexts.
            unsafe { drop(Box::from_raw(context.cast::<WindowKeys>())) };
        }
        let context = handler.map_or(std::ptr::null_mut(), |f| Box::into_raw(Box::new(f)).cast());
        unsafe { td_media_window_keys(self.raw.as_ptr(), escape, edit, capture, context, motion, send, destroy) };
    }

    /// Resolve only this live viewport on the AppKit thread. Do not hold
    /// session, decoder or audio locks while calling into AppKit.
    pub fn drag_hit(&self, parent: isize) -> Option<[i32; 4]> {
        let mut hit = [0; 4];
        unsafe { td_media_drag_hit(self.raw.as_ptr(), parent, hit.as_mut_ptr()) }.then_some(hit)
    }

    /// Advances with the pixel buffer used for snapshots, even while hidden.
    pub fn decoded_frames(&self) -> u64 {
        unsafe { td_media_decoded(self.raw.as_ptr()) }
    }

    /// Unique frames enqueued to the display layer, not monitor refreshes.
    pub fn submitted_frames(&self) -> u64 {
        unsafe { td_media_submitted(self.raw.as_ptr()) }
    }

    /// Monotonic sample time (µs), render opportunities and dropped frames.
    pub fn renderer_metrics(&self) -> Option<[u64; 3]> {
        let mut sample = [0; 3];
        unsafe { td_media_metrics(self.raw.as_ptr(), sample.as_mut_ptr()) }.then_some(sample)
    }

    pub fn is_black(&self) -> bool {
        unsafe { td_media_is_black(self.raw.as_ptr()) }
    }

    pub fn snapshot(&self) -> Option<Vec<u8>> {
        let mut size = 0;
        let ptr = NonNull::new(unsafe { td_media_snapshot(self.raw.as_ptr(), &mut size) })?;
        let bytes = unsafe { slice::from_raw_parts(ptr.as_ptr(), size) }.to_vec();
        unsafe { free(ptr.as_ptr().cast()) };
        Some(bytes)
    }

    /// Returns decoded dimensions and the actual VideoToolbox acceleration state.
    pub fn decode(&self, frame: &[u8], hardware: bool) -> Option<(u32, u32, bool)> {
        self.decode_annex_b(frame, hardware, false)
    }

    pub fn decode_annex_b(&self, frame: &[u8], hardware: bool, hevc: bool) -> Option<(u32, u32, bool)> {
        let mut packet = self.video.lock().ok()?;
        let [vps, sps, pps] = parameter_sets(frame, &mut packet, hevc)?;
        let mut info = [0_u32; 3];
        let status = unsafe {
            td_media_decode(
                self.raw.as_ptr(),
                vps.as_ptr(),
                vps.len(),
                sps.as_ptr(),
                sps.len(),
                pps.as_ptr(),
                pps.len(),
                packet.as_ptr(),
                packet.len(),
                hardware,
                info.as_mut_ptr(),
            )
        };
        (status != 0).then_some((info[0], info[1], info[2] != 0))
    }

    pub fn decode_av1(&self, bytes: &[u8], key: bool) -> Option<(u32, u32, bool)> {
        if !supports_av1() { return None; }
        let config = av1::parse(bytes, key)?;
        let (record, w, h) = config.as_ref().map_or((&[][..], 0, 0), |c| {
            (c.record.as_slice(), c.width, c.height)
        });
        let _video = self.video.lock().ok()?;
        let mut info = [0u32; 3];
        // Both slices remain alive for the synchronous VideoToolbox call.
        let ok = unsafe {
            td_media_decode_av1(self.raw.as_ptr(), record.as_ptr(), record.len(), w, h,
                bytes.as_ptr(), bytes.len(), info.as_mut_ptr())
        };
        (ok != 0).then_some((info[0], info[1], info[2] != 0))
    }

    pub fn setup_audio(&self, samples: u32) -> bool {
        self.audio
            .lock()
            .unwrap()
            .start(samples, Instant::now(), |n| unsafe {
                td_media_audio_setup(self.raw.as_ptr(), n)
            })
    }

    pub fn stop_audio(&self) {
        let mut audio = self.audio.lock().unwrap();
        *audio = Playback::default();
        unsafe { td_media_audio_setup(self.raw.as_ptr(), 0); }
    }

    pub fn audio_status(&self) -> &'static str {
        self.audio.lock().unwrap().status(Instant::now())
    }

    pub fn audio(&self, bytes: &[u8], volume: u8) -> bool {
        self.audio.lock().unwrap().submit(
            Instant::now(),
            |n| unsafe { td_media_audio_setup(self.raw.as_ptr(), n) },
            || unsafe {
                td_media_audio(
                    self.raw.as_ptr(),
                    bytes.as_ptr(),
                    bytes.len(),
                    volume.min(100),
                )
            },
        )
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        unsafe { td_media_free(self.raw.as_ptr()) };
    }
}

// Moonlight supplies an Annex B access unit. VideoToolbox uses 4-byte lengths
// with SPS/PPS carried separately in the format description.
#[cfg(test)]
fn avcc<'a>(bytes: &'a [u8], packet: &mut Vec<u8>) -> Option<(&'a [u8], &'a [u8])> {
    let [_, sps, pps] = parameter_sets(bytes, packet, false)?;
    Some((sps,pps))
}

fn parameter_sets<'a>(bytes: &'a [u8], packet: &mut Vec<u8>, hevc: bool) -> Option<[&'a [u8];3]> {
    if bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    packet.clear();
    let mut sets = [&bytes[..0];3];
    let mut begin = None;
    let mut slice = false;
    let mut zeros = 0;
    for (i, byte) in bytes.iter().copied().chain([0, 0, 1]).enumerate() {
        if byte == 0 {
            zeros += 1;
            continue;
        }
        if byte == 1 && zeros >= 2 {
            if let Some(start) = begin {
                let nal: &[u8] = bytes.get(start..i - zeros)?;
                let kind = if hevc {
                    if nal.len()<2 || nal[1]&7==0{return None}
                    (nal[0]>>1)&63
                }else{nal.first()? & 0x1f};
                match (hevc,kind) {
                    (true,32) => sets[0] = nal,
                    (true,33)|(false,7) => sets[1] = nal,
                    (true,34)|(false,8) => sets[2] = nal,
                    _ => {
                        slice |= if hevc {kind<=31}else{matches!(kind, 1 | 5)};
                        packet.extend_from_slice(&(nal.len() as u32).to_be_bytes());
                        packet.extend_from_slice(nal);
                    }
                }
            } else if i != zeros {
                return None;
            }
            begin = Some(i + 1);
        }
        zeros = 0;
    }
    let expected = &sets[usize::from(!hevc)..];
    (slice && (expected.iter().all(|s|s.is_empty()) || expected.iter().all(|s|!s.is_empty()))).then_some(sets)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires FFmpeg with libsvtav1 and a Mac with AV1 hardware decoding"]
    fn macos_av1_video_toolbox() {
        assert!(supports_av1(), "hardware AV1 unavailable");
        let output = std::process::Command::new("ffmpeg")
            .args(["-v", "error", "-f", "lavfi", "-i", "color=red:size=320x240:rate=30",
                "-vframes", "1", "-c:v", "libsvtav1", "-preset", "12", "-f", "obu", "pipe:1"])
            .output().unwrap();
        assert!(output.status.success());
        let media = Media::new().unwrap();
        assert_eq!(media.decode_av1(&output.stdout, true), Some((320, 240, true)));
        assert_snapshot_color(&media.snapshot().unwrap(), [255, 0, 0]);
    }

    #[test]
    #[ignore = "requires FFmpeg with libx265 and a Mac with HEVC hardware decoding"]
    fn macos_hevc_video_toolbox() {
        let output = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel", "error", "-f", "lavfi", "-i",
                "color=red:size=320x240:rate=30,drawbox=color=blue:t=fill:enable='eq(n,1)'",
                "-vframes", "2", "-c:v", "libx265", "-tune", "zerolatency", "-x265-params",
                "aud=1:scenecut=0:bframes=0:log-level=error", "-f", "hevc", "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        let mut starts: Vec<_> = output.stdout.windows(6).enumerate()
            .filter_map(|(i, nal)| (nal == [0, 0, 0, 1, 70, 1]).then_some(i))
            .collect();
        assert_eq!(starts.len(), 2);
        starts.push(output.stdout.len());
        let media = Media::new().unwrap();
        for (range, rgb) in starts.windows(2).zip([[255, 0, 0], [0, 0, 255]]) {
            let unit = &output.stdout[range[0]..range[1]];
            assert_eq!(media.decode_annex_b(unit, true, true), Some((320, 240, true)));
            assert_snapshot_color(&media.snapshot().unwrap(), rgb);
        }
    }

    #[test]
    fn hevc_requires_complete_parameter_sets_and_valid_slice_headers() {
        let unit=[0,0,1,64,1,4,0,0,1,66,1,5,0,0,1,68,1,6,0,0,1,38,1,7];
        let mut data=vec![];
        let sets=parameter_sets(&unit,&mut data,true).unwrap();
        assert_eq!(sets,[&unit[3..6],&unit[9..12],&unit[15..18]]);
        assert_eq!(data,[0,0,0,3,38,1,7]);
        assert!(parameter_sets(&unit[6..],&mut data,true).is_none());
        assert!(parameter_sets(&unit[18..],&mut data,true).is_some());
        assert!(parameter_sets(&[0,0,1,38,0,1],&mut data,true).is_none());
    }

    #[test]
    fn macos_annex_b_both_prefix_sizes_and_truncated_data() {
        let mut packet = vec![];
        let unit = [
            0, 0, 1, 0x67, 2, 0, 0, 0, 1, 0x68, 3, 0, 0, 1, 0x65, 4, 0, 0, 3, 1,
        ];
        assert_eq!(avcc(&unit, &mut packet), Some((&unit[3..5], &unit[9..11])));
        assert_eq!(packet, [0, 0, 0, 6, 0x65, 4, 0, 0, 3, 1]);
        for invalid in [
            &unit[..0],
            &unit[..3],
            &unit[..11],
            &[0, 0, 1, 7, 0, 0, 1, 5],
            &[1, 2, 3],
        ] {
            assert_eq!(avcc(invalid, &mut packet), None);
        }
    }

    fn assert_snapshot_color(png: &[u8], expected: [u8; 3]) {
        use std::{io::Write, process::Stdio};

        let mut ffmpeg = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "image2pipe",
                "-c:v",
                "png",
                "-i",
                "pipe:0",
                "-frames:v",
                "1",
                "-pix_fmt",
                "rgb24",
                "-f",
                "rawvideo",
                "pipe:1",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        ffmpeg.stdin.take().unwrap().write_all(png).unwrap();
        let output = ffmpeg.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 320 * 240 * 3);
        // Allow for YUV range and color matrix conversions on different Macs.
        let tolerance = if expected == [0; 3] { 8 } else { 48 };
        let matching = output
            .stdout
            .chunks_exact(3)
            .filter(|rgb| {
                rgb.iter()
                    .zip(expected)
                    .all(|(&value, target)| value.abs_diff(target) <= tolerance)
            })
            .count();
        assert!(
            matching >= 320 * 240 * 99 / 100,
            "expected RGB {expected:?}, only {matching} of 76800 pixels matched, first pixel {:?}",
            &output.stdout[..3]
        );
    }

    #[test]
    #[ignore = "requires FFmpeg with libx264 and macOS audio output"]
    fn macos_video_toolbox_and_opus() {
        // A red IDR followed by black and blue delta frames catches both
        // permanently black snapshots and stale frames after a black scene.
        let ffmpeg = std::process::Command::new("ffmpeg")
            .args([
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                concat!(
                    "color=red:size=320x240:rate=30,",
                    "drawbox=color=black:t=fill:enable='eq(n,1)',",
                    "drawbox=color=blue:t=fill:enable='eq(n,2)'"
                ),
                "-vframes",
                "3",
                "-c:v",
                "libx264",
                "-tune",
                "zerolatency",
                "-x264-params",
                "aud=1:scenecut=0:bframes=0",
                "-f",
                "h264",
                "pipe:1",
            ])
            .output()
            .unwrap();
        assert!(
            ffmpeg.status.success(),
            "{}",
            String::from_utf8_lossy(&ffmpeg.stderr)
        );
        // Deliver one Annex B access unit at a time, as Moonlight does.
        let mut offsets: Vec<_> = ffmpeg
            .stdout
            .windows(5)
            .enumerate()
            .filter_map(|(i, bytes)| (bytes == [0, 0, 0, 1, 9]).then_some(i))
            .collect();
        assert_eq!(offsets.len(), 3);
        offsets.push(ffmpeg.stdout.len());
        for prefer_hardware in [true, false] {
            let media = Media::new().unwrap();
            let colors = [[255, 0, 0], [0, 0, 0], [0, 0, 255]];
            assert_eq!(media.decoded_frames(), 0);
            for (index, (bounds, expected)) in offsets.windows(2).zip(colors).enumerate() {
                let unit = &ffmpeg.stdout[bounds[0]..bounds[1]];
                let (w, h, hardware) = media.decode(unit, prefer_hardware).unwrap();
                assert_eq!(media.decoded_frames(), (index + 1) as u64);
                assert_eq!((w, h), (320, 240));
                assert!(
                    prefer_hardware || !hardware,
                    "software decoder was requested"
                );
                assert_eq!(
                    media.submitted_frames(),
                    0,
                    "a detached decoder has no display"
                );
                assert_eq!(media.is_black(), expected == [0, 0, 0]);
                assert_snapshot_color(&media.snapshot().unwrap(), expected);
                eprintln!(
                    "VideoToolbox prefer_hardware={prefer_hardware} hardware={hardware} RGB {expected:?} passed"
                );
            }
            if prefer_hardware {
                assert!(media.setup_audio(960));
                assert!(media.audio(&[0xfc, 0xff, 0xfe], 0));
            }
        }
    }
}
