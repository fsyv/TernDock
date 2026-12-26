//! Opt-in stereo round trip for a local streaming test. Only the two quiet,
//! generated signals are played. Returned Opus is analysed in memory, never
//! replayed or saved. Standard input is a sequence of u16-LE sizes + packets,
//! terminated by zero. The device and system volume are never changed.

#[cfg(not(windows))]
fn main() {
    eprintln!("audio_probe requires the Windows audio backend");
    std::process::exit(1);
}

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    match std::env::args().nth(1).as_deref() {
        Some("--stereo-loopback") => probe::run(true),
        Some("--check-signal") => probe::run(false),
        _ => Err("Use --stereo-loopback for test tones or --check-signal for decode only".into()),
    }
}

#[cfg(windows)]
mod probe {
    use opus::{Application, Channels, Decoder, Encoder};
    use std::{
        error::Error,
        f32::consts::TAU,
        io::{self, Read},
        thread,
        time::{Duration, Instant},
    };
    use terndock_desktop_media::{AudioConfig, audio::AudioOutput};

    const RATE: u32 = 48_000;
    const FRAMES: usize = 480;
    type Pcm = [f32; FRAMES * 2];
    // Frequencies are whole cycles in a 10 ms packet. The middle pattern
    // must never be observed, including after the output is unmuted.
    const MARKERS: [[usize; 2]; 3] = [[6, 13], [9, 16], [13, 6]];

    fn tone(cycles: [usize; 2], gain: f32) -> Pcm {
        std::array::from_fn(|i| {
            let phase = TAU * (i / 2 * cycles[i % 2]) as f32 / FRAMES as f32;
            gain * 0.02 * phase.sin()
        })
    }

    fn play() -> Result<(), Box<dyn Error>> {
        let output = AudioOutput::default();
        output.setup(
            1,
            &AudioConfig {
                sample_rate: RATE,
                channels: 2,
                streams: 1,
                coupled_streams: 1,
                samples_per_frame: FRAMES as u32,
                mapping: vec![0, 1],
            },
        )?;
        let mut encoder = Encoder::new(RATE, Channels::Stereo, Application::LowDelay)?;
        let mut packet = [0u8; 1275];
        let start = Instant::now();
        for n in 0..190 {
            let now = Duration::from_millis(n * 10);
            thread::sleep(now.saturating_sub(start.elapsed()));
            let step = n % 50;
            let index = (n / 50) as usize;
            if step == 0 {
                output.set_muted(index == 2);
            }
            let pcm = if index != 0 && (10..38).contains(&step) {
                let gain = (step - 9).min(38 - step).min(3) as f32 / 3.;
                tone(MARKERS[index - 1], gain)
            } else {
                [0.; FRAMES * 2]
            };
            let len = encoder.encode_float(&pcm, &mut packet)?;
            output.submit(1, &packet[..len]);
        }
        thread::sleep(Duration::from_millis(100));
        output.stop(1);
        Ok(())
    }

    fn magnitude(pcm: &Pcm, channel: usize, cycles: usize) -> f32 {
        let (mut x, mut y) = (0., 0.);
        for i in 0..FRAMES {
            let value = pcm[2 * i + channel];
            let (sin, cos) = (TAU * (cycles * i) as f32 / FRAMES as f32).sin_cos();
            x += value * cos;
            y += value * sin;
        }
        x.hypot(y) * 2. / FRAMES as f32
    }

    fn matches(pcm: &Pcm, cycles: [usize; 2]) -> bool {
        (0..2).all(|ch| {
            let expected = magnitude(pcm, ch, cycles[ch]);
            expected > 0.0001 && expected > 3. * magnitude(pcm, 1 - ch, cycles[ch])
        })
    }

    pub(super) fn run(loopback: bool) -> Result<(), Box<dyn Error>> {
        let mut input = io::stdin().lock();
        let mut decoder = Decoder::new(RATE, Channels::Stereo)?;
        let mut hits = [0u32; 3];
        let mut count = 0;
        let mut signal = 0;
        let player = loopback.then(|| thread::spawn(|| play().map_err(|e| e.to_string())));
        let mut buf = [0u8; 1275];
        loop {
            let mut size = [0; 2];
            input.read_exact(&mut size)?;
            let n = usize::from(u16::from_le_bytes(size));
            if n == 0 {
                break;
            }
            let packet = buf.get_mut(..n).ok_or("Oversized Opus packet")?;
            input.read_exact(packet)?;
            let mut pcm = [0.; FRAMES * 2];
            if decoder.decode_float(packet, &mut pcm, false)? != FRAMES {
                return Err("Unexpected frame duration".into());
            }
            count += 1;
            if !loopback {
                // Require sustained signal, not just an isolated click or codec noise.
                let power = pcm.iter().map(|s| s * s).sum::<f32>() / pcm.len() as f32;
                if power > 1e-6 {
                    signal += 1;
                }
                continue;
            }
            for (index, marker) in MARKERS.into_iter().enumerate() {
                if matches(&pcm, marker) {
                    hits[index] += 1;
                }
            }
        }
        let Some(player) = player else {
            println!("10ms Opus packets={count}, above -60 dBFS={signal}");
            if signal < 5 {
                return Err("No sustained audio signal".into());
            }
            return Ok(());
        };
        player.join().map_err(|_| "Output thread stopped")??;
        println!(
            "10ms Opus packets={count}, stereo detections before mute={} while muted={} after unmute={}",
            hits[0], hits[1], hits[2]
        );
        if hits[0] < 12 || hits[1] != 0 || hits[2] < 12 {
            return Err("Stereo signal missing, swapped, mixed down or audible during mute".into());
        }
        Ok(())
    }

    #[test]
    fn rejects_silence_channel_swap_and_mono() {
        let stereo = tone(MARKERS[0], 1.);
        assert!(matches(&stereo, MARKERS[0]));
        assert!(!matches(&stereo, MARKERS[1]));
        assert!(!matches(&stereo, MARKERS[2]));
        assert!(!matches(&[0.; FRAMES * 2], MARKERS[0]));
        let mono = std::array::from_fn(|i| (stereo[i & !1] + stereo[i | 1]) * 0.5);
        assert!(!matches(&mono, MARKERS[0]));
    }
}
