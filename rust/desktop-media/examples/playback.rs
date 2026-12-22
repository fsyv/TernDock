//! Pipe framed Annex B or low-overhead AV1 units into the live D3D11 player.
//! Each unit starts with a 32-bit little-endian byte length. Finish with EOF.
//! The window stays hidden. No pictures are saved or printed. Reports measure
//! render throughput including input pacing and a final GPU completion query.
//! See examples/playback.md for invocation and interpretation.

#[cfg(not(windows))]
fn main() {
    eprintln!("playback requires Windows and D3D11");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> std::io::Result<()> {
    playback::run()
}

#[cfg(windows)]
mod playback {
    use std::{
        env,
        io::{self, Read},
        ptr::{null, null_mut},
        time::{Duration, Instant},
    };
    use terndock_desktop_media::{
        VIDEO_AV1, VIDEO_H264, VIDEO_HEVC,
        video::{FrameColor, PresentationCadence, Scaling, SubmissionTiming, Video},
    };
    use windows_sys::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{CreateWindowExW, DestroyWindow, WS_POPUP},
    };

    const LIMIT: usize = 16 * 1024 * 1024;
    const USAGE: &str = "playback <h264|hevc|av1> <width> <height> [--require-hardware] [--require-continuous [--target-fps <fps>]] [--verify-counter <x> <y> <pitch> [--compare-software]]";

    // A frame can be decoded and presented successfully even if the host
    // captured the wrong monitor, a black frame, or the same frame forever.
    // Read only a synthetic 16-bit black/white strip at normalized positions.
    struct Counter {
        origin: (f64, f64),
        pitch: f64,
        previous: Option<u16>,
        samples: u32,
    }

    impl Counter {
        fn new(x: f64, y: f64, pitch: f64) -> io::Result<Self> {
            if !(0.0..1.0).contains(&x)
                || !(0.0..1.0).contains(&y)
                || !(0.0..1.0).contains(&pitch)
                || pitch == 0.0
                || x + 15.0 * pitch >= 1.0
            {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE));
            }
            Ok(Self {
                origin: (x, y),
                pitch,
                previous: None,
                samples: 0,
            })
        }

        fn read(&self, width: u32, height: u32, rgba: &[u8]) -> io::Result<u16> {
            let row = (self.origin.1 * f64::from(height)) as usize;
            let mut value = 0u16;
            for bit in 0..16 {
                let col =
                    ((self.origin.0 + f64::from(bit) * self.pitch) * f64::from(width)) as usize;
                let index = (row * width as usize + col) * 4;
                let white = match rgba.get(index..index + 3) {
                    Some(rgb) if rgb.iter().all(|&v| v > 175) => 1,
                    Some(rgb) if rgb.iter().all(|&v| v < 80) => 0,
                    _ => return Err(io::Error::other("test strip missing or obscured")),
                };
                value = (value << 1) | white;
            }
            Ok(value)
        }

        fn check(&mut self, width: u32, height: u32, rgba: &[u8]) -> io::Result<()> {
            let value = self.read(width, height, rgba)?;
            if let Some(last) = self.previous.replace(value)
                && value <= last
            {
                return Err(io::Error::other(format!(
                    "rendered frame counter did not advance ({last} -> {value})"
                )));
            }
            self.samples += 1;
            Ok(())
        }
    }

    fn dimension(value: Option<String>) -> io::Result<u32> {
        value
            .and_then(|value| value.parse().ok())
            .filter(|n| (1..=8192).contains(n))
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))
    }

    fn read_unit(input: &mut impl Read, buf: &mut Vec<u8>, format: i32) -> io::Result<bool> {
        let mut header = [0; 4];
        // EOF is legal only between two complete units.
        if input.read(&mut header[..1])? == 0 {
            return Ok(false);
        }
        input.read_exact(&mut header[1..])?;
        let n = u32::from_le_bytes(header) as usize;
        if !(4..=LIMIT).contains(&n) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid unit length",
            ));
        }
        buf.resize(n, 0);
        input.read_exact(buf)?;
        // The session reader checks the complete OBU list. Keep the two wire
        // formats distinct here too, before sending the unit to the decoder.
        let framed = if format == VIDEO_AV1 {
            buf[0] & 0x83 == 2
        } else {
            matches!(&buf[..], [0, 0, 1, _, ..] | [0, 0, 0, 1, _, ..])
        };
        if !framed {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "video framing does not match the requested codec",
            ));
        }
        Ok(true)
    }

    struct Window(HWND);

    #[derive(Clone, Copy, Default)]
    struct Sample {
        unit: u64,
        interval: Duration,
        submit: Duration,
        stages: SubmissionTiming,
    }

    impl Sample {
        fn print(self, label: &str) {
            let ms = |ns: u64| ns as f64 / 1_000_000.;
            let t = self.stages;
            println!(
                "{label} unit={} interval_ms={:.3} submit_ms={:.3} send_ms={:.3} \
                 receive_ms={:.3} render_ms={:.3} present_ms={:.3}",
                self.unit,
                self.interval.as_secs_f64() * 1000.,
                self.submit.as_secs_f64() * 1000.,
                ms(t.send_ns),
                ms(t.receive_ns),
                ms(t.render_ns),
                ms(t.present_ns)
            );
        }
    }

    impl Window {
        fn new(width: u32, height: u32) -> io::Result<Self> {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let handle = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    null(),
                    WS_POPUP,
                    0,
                    0,
                    width as i32,
                    height as i32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                )
            };
            if handle.is_null() {
                return Err(io::Error::last_os_error());
            }
            Ok(Self(handle))
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            unsafe { DestroyWindow(self.0) };
        }
    }

    pub fn run() -> io::Result<()> {
        let mut args = env::args().skip(1);
        let codec = args.next().unwrap_or_default();
        let format = match codec.as_str() {
            "h264" => VIDEO_H264,
            "hevc" => VIDEO_HEVC,
            "av1" => VIDEO_AV1,
            _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
        };
        let (width, height) = (dimension(args.next())?, dimension(args.next())?);
        let mut strict = false;
        let mut cadence = None;
        let mut target_fps = None;
        let mut counter = None;
        let mut compare = false;
        while let Some(flag) = args.next() {
            match flag.as_str() {
                "--require-hardware" if !strict => strict = true,
                "--require-continuous" if cadence.is_none() => {
                    cadence = Some(PresentationCadence::default())
                }
                "--target-fps" if cadence.is_some() && target_fps.is_none() => {
                    let fps = dimension(args.next())?;
                    target_fps = Some(fps);
                }
                "--compare-software" if !compare && counter.is_some() => compare = true,
                "--verify-counter" if counter.is_none() => {
                    let mut number = || {
                        args.next()
                            .and_then(|a| a.parse::<f64>().ok())
                            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, USAGE))
                    };
                    counter = Some(Counter::new(number()?, number()?, number()?)?);
                }
                _ => return Err(io::Error::new(io::ErrorKind::InvalidInput, USAGE)),
            }
        }

        let window = Window::new(width, height)?;
        // SAFETY: window is local to this thread and outlives the decoder.
        let mut decoder = unsafe { Video::open(window.0, width, height, format as u32, true) }?;
        decoder.configure(Scaling::Fit, true);
        // Independent decode of the very same access units, never a recording.
        let reference_window = compare.then(|| Window::new(width, height)).transpose()?;
        let mut reference = reference_window
            .as_ref()
            .map(|w| {
                // SAFETY: the second HWND is owned here and dropped after this decoder.
                unsafe { Video::open(w.0, width, height, format as u32, false) }
            })
            .transpose()?;
        let mut input = io::stdin().lock();
        let mut buf = Vec::new();
        if !read_unit(&mut input, &mut buf, format)? {
            return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "empty stream"));
        }
        let mut units = 0u64;
        let mut submit = Duration::ZERO;
        let mut peak_submit = Duration::ZERO;
        let mut peak_unit = 0;
        let mut long_submits = 0;
        let mut presented = 0;
        let mut last_present = None;
        let mut first_present = None;
        let mut longest = Sample::default();
        let mut stalls = Vec::with_capacity(8);
        let start = Instant::now();
        let mut next_read = start + Duration::from_secs(1);
        let mut failures = 0;
        let mut small_units = 0;
        let mut black_units = 0;
        loop {
            units += 1;
            let tick = Instant::now();
            let mut stages = SubmissionTiming::default();
            decoder.submit_with_timing(
                &buf,
                width,
                height,
                0,
                FrameColor::default(),
                cadence.as_ref().map(|_| &mut stages),
            )?;
            let finished = Instant::now();
            let spent = finished - tick;
            if let Some(cadence) = &mut cadence {
                let count = decoder.presentation_counts().presented();
                if count > presented && finished - start >= Duration::from_secs(1) {
                    first_present.get_or_insert(finished);
                    cadence.presented(finished);
                    if let Some(last) = last_present.replace(finished) {
                        let sample = Sample {
                            unit: units,
                            interval: finished - last,
                            submit: spent,
                            stages,
                        };
                        if sample.submit > longest.submit {
                            longest = sample;
                        }
                        // Never block the playback thread printing a stall.
                        if sample.interval >= Duration::from_millis(100) && stalls.len() < 8 {
                            stalls.push(sample);
                        }
                    }
                }
                presented = count;
            }
            submit += spent;
            // Only measure the actual hardware/software submit call. A pipe
            // wait, first-frame setup or an optional pixel probe is separate.
            if tick.duration_since(start) >= Duration::from_secs(1) {
                if spent > peak_submit {
                    peak_submit = spent;
                    peak_unit = units;
                }
                long_submits += u64::from(spent >= Duration::from_millis(100));
            }
            if let Some(reference) = &mut reference {
                reference.submit_with_color(&buf, width, height, 0, FrameColor::default())?;
            }
            // A single black flash can fall between the timed samples. On a
            // moving test chart inspect unusually small units as well. Small
            // size alone is never considered evidence of a blank picture.
            if counter.is_some()
                && buf.len() < width as usize * height as usize / 200
                && start.elapsed() >= Duration::from_secs(1)
            {
                small_units += 1;
                if decoder.is_black() {
                    let other = reference.as_mut().map(|r| r.is_black());
                    black_units += 1;
                    if black_units <= 5 {
                        eprintln!(
                            "black picture at frame {units}, bytes={}, software_black={other:?}",
                            buf.len()
                        );
                    }
                    failures += 1;
                }
            }
            if let Some(counter) = &mut counter
                && Instant::now() >= next_read
            {
                let (w, h, pixels) = decoder.snapshot()?;
                if let Err(error) = counter.check(w, h, &pixels) {
                    eprintln!(
                        "picture probe failed at {:.3}s on frame {units}: {error}, black={}, bytes={}",
                        start.elapsed().as_secs_f64(),
                        decoder.is_black(),
                        buf.len()
                    );
                    failures += 1;
                }
                if let Some(reference) = &mut reference {
                    let (w, h, sample) = reference.snapshot()?;
                    let other = counter.read(w, h, &sample).ok();
                    if other != counter.previous || other.is_none() {
                        eprintln!(
                            "counter mismatch on frame {units}: hardware={:?} software={other:?}",
                            counter.previous
                        );
                        failures += 1;
                    }
                }
                next_read = Instant::now() + Duration::from_millis(if compare { 150 } else { 500 });
            }
            if !read_unit(&mut input, &mut buf, format)? {
                break;
            }
        }
        let drained = decoder.finish(width, height, 0)?;
        let fence = Instant::now();
        decoder.wait_gpu(Duration::from_secs(5))?;
        let elapsed = start.elapsed().as_secs_f64();
        let gpu_wait_ms = fence.elapsed().as_secs_f64() * 1000.0;
        let counts = decoder.presentation_counts();
        let (src_w, src_h) = decoder.presented_size().unwrap_or_default();
        println!(
            "hidden_hwnd codec={codec} source={src_w}x{src_h} target={width}x{height} \
             adapter={:08x} units={units} decoded={} hardware_decoded={} drained={drained} \
             presented={} direct_gpu={} cpu_converted={} occluded={} submit_ms={:.3} \
             gpu_wait_ms={gpu_wait_ms:.3} elapsed_ms={:.3} render_fps={:.2} \
             steady_submit_max_ms={:.3} peak_unit={peak_unit} submits_ge_100ms={long_submits}",
            decoder.adapter_id().unwrap_or_default(),
            counts.decoded,
            counts.hardware_decoded,
            counts.presented(),
            counts.direct_gpu,
            counts.cpu_converted,
            counts.occluded,
            submit.as_secs_f64() * 1000.0,
            elapsed * 1000.0,
            counts.presented() as f64 / elapsed,
            peak_submit.as_secs_f64() * 1000.0,
        );
        if counts.decoded != units || counts.presented() != units {
            return Err(io::Error::other(
                "expected one presented frame per access unit",
            ));
        }
        if strict && counts.hardware_decoded != units {
            return Err(io::Error::other("D3D11VA was required for every frame"));
        }
        if let Some(mut cadence) = cadence {
            longest.print("hidden_peak_picture_submit");
            for stall in stalls {
                stall.print("hidden_picture_stall");
            }
            let sample = cadence
                .take_sample()
                .ok_or_else(|| io::Error::other("no valid steady presentation sample"))?;
            // Count only distinct presenting submissions, excluding warmup and GPU drain.
            let span = last_present.unwrap().duration_since(first_present.unwrap());
            let steady_fps = sample.count as f64 / span.as_secs_f64();
            println!(
                "hidden_presenter_intervals={} p95_ms={:.3} max_ms={:.3} intervals_ge_100ms={} steady_present_fps={steady_fps:.2}",
                sample.count,
                sample.p95.as_secs_f64() * 1000.0,
                sample.maximum.as_secs_f64() * 1000.0,
                sample.stalls
            );
            if let Some(fps) = target_fps {
                if (src_w, src_h) != (width, height) {
                    return Err(io::Error::other(
                        "decoded picture size differs from the requested stream",
                    ));
                }
                if !steady_fps.is_finite() || steady_fps < f64::from(fps) * 0.95 {
                    return Err(io::Error::other("steady presentation below 95% of target"));
                }
            }
            if sample.stalls != 0 {
                return Err(io::Error::other(
                    "presentation stalled during continuous motion",
                ));
            }
        }
        if let Some(reference) = reference {
            let counts = reference.presentation_counts();
            if counts.hardware_decoded != 0 || counts.presented() != units {
                return Err(io::Error::other(
                    "software reference did not present every frame",
                ));
            }
            println!("software_reference_presented={}", counts.presented());
        }
        if let Some(counter) = counter {
            if counter.samples < 4 {
                return Err(io::Error::other("not enough samples to verify motion"));
            }
            println!(
                "advancing_counter_samples={} small_units_checked={small_units} black_units={black_units}",
                counter.samples
            );
            if failures > 0 {
                return Err(io::Error::other(format!(
                    "{failures} invalid picture samples"
                )));
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn reject_black_frozen_reversed_and_obscured_counters() {
            let mut counter = Counter::new(0.5 / 16., 0.5, 1. / 16.).unwrap();
            let mut pixels = [0u8; 16 * 4];
            counter.check(16, 1, &pixels).unwrap();
            assert!(counter.check(16, 1, &pixels).is_err());
            pixels[60..].fill(240);
            counter.check(16, 1, &pixels).unwrap();
            assert!(counter.check(16, 1, &pixels).is_err());
            pixels[60..].fill(0);
            assert!(counter.check(16, 1, &pixels).is_err());
            pixels[0..4].fill(128);
            assert!(counter.check(16, 1, &pixels).is_err());
            assert!(Counter::new(f64::NAN, 0.5, 0.02).is_err());
            assert!(Counter::new(0.1, 0.5, 0.07).is_err());
        }

        #[test]
        fn adjacent_units_can_mix_start_codes() {
            let mut input = &[4, 0, 0, 0, 0, 0, 1, 9, 5, 0, 0, 0, 0, 0, 0, 1, 0x46][..];
            let mut buf = vec![];
            assert!(read_unit(&mut input, &mut buf, VIDEO_H264).unwrap());
            assert_eq!(buf, [0, 0, 1, 9]);
            assert!(read_unit(&mut input, &mut buf, VIDEO_HEVC).unwrap());
            assert_eq!(buf, [0, 0, 0, 1, 0x46]);
            assert!(!read_unit(&mut input, &mut buf, VIDEO_HEVC).unwrap());
        }

        #[test]
        fn av1_units_are_not_annex_b() {
            let mut buf = vec![];
            let obu = &[5, 0, 0, 0, 0x12, 0, 0x32, 1, 0x10][..];
            assert!(read_unit(&mut &obu[..], &mut buf, VIDEO_AV1).unwrap());
            assert!(read_unit(&mut &obu[..], &mut buf, VIDEO_HEVC).is_err());
            let mut annex_b = &[4, 0, 0, 0, 0, 0, 1, 9][..];
            assert!(read_unit(&mut annex_b, &mut buf, VIDEO_AV1).is_err());
        }

        #[test]
        fn malformed_input_cannot_pass_as_eof_or_allocate_excessively() {
            let mut buf = vec![];
            for (mut bytes, kind) in [
                (&[1, 2][..], io::ErrorKind::UnexpectedEof),
                (&[7, 0, 0, 0, 0, 0, 1], io::ErrorKind::UnexpectedEof),
                (&[0xff; 4], io::ErrorKind::InvalidData),
                (&[0; 4], io::ErrorKind::InvalidData),
                (&[4, 0, 0, 0, 0, 0, 0, 1], io::ErrorKind::InvalidData),
                (&[4, 0, 0, 0, 0, 2, 1, 3], io::ErrorKind::InvalidData),
            ] {
                assert_eq!(
                    read_unit(&mut bytes, &mut buf, VIDEO_H264)
                        .unwrap_err()
                        .kind(),
                    kind
                );
                assert!(buf.capacity() < 1024);
            }
        }
    }
}
