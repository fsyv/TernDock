//! Safe macOS boundary. A Media instance owns one decoder and audio engine.
//! AppKit resolves the window identity itself, never dereferencing caller input.
use super::macos_audio::Playback;
use std::{ffi::c_void, ptr::NonNull, slice, sync::Mutex, time::Instant};

unsafe extern "C" {
    fn td_screen_mode(parent: isize, mode: *mut u32) -> bool;
    fn td_media_new() -> *mut c_void;
    fn td_media_submitted(media: *mut c_void) -> u64;
    fn td_media_free(media: *mut c_void);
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

pub fn screen_mode(window: isize) -> Option<[u32; 3]> {
    let mut mode = [0; 3];
    unsafe { td_screen_mode(window, mode.as_mut_ptr()) }.then_some(mode)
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

    /// Unique frames enqueued to the display layer, not monitor refreshes.
    pub fn submitted_frames(&self) -> u64 {
        unsafe { td_media_submitted(self.raw.as_ptr()) }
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
        let mut packet = self.video.lock().ok()?;
        let (sps, pps) = avcc(frame, &mut packet)?;
        let mut info = [0_u32; 3];
        let status = unsafe {
            td_media_decode(
                self.raw.as_ptr(),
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

    pub fn setup_audio(&self, samples: u32) -> bool {
        self.audio
            .lock()
            .unwrap()
            .start(samples, Instant::now(), |n| unsafe {
                td_media_audio_setup(self.raw.as_ptr(), n)
            })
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
fn avcc<'a>(bytes: &'a [u8], packet: &mut Vec<u8>) -> Option<(&'a [u8], &'a [u8])> {
    if bytes.len() > 32 * 1024 * 1024 {
        return None;
    }
    packet.clear();
    let (mut sps, mut pps) = (&bytes[..0], &bytes[..0]);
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
                match nal.first()? & 0x1f {
                    7 => sps = nal,
                    8 => pps = nal,
                    kind => {
                        slice |= matches!(kind, 1 | 5);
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
    (slice && sps.is_empty() == pps.is_empty()).then_some((sps, pps))
}

#[cfg(test)]
mod tests {
    use super::*;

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
            for (bounds, expected) in offsets.windows(2).zip(colors) {
                let unit = &ffmpeg.stdout[bounds[0]..bounds[1]];
                let (w, h, hardware) = media.decode(unit, prefer_hardware).unwrap();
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
