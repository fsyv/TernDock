use std::{
    error::Error,
    fmt,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{MIC_BITRATE, MIC_FRAME_SAMPLES, MIC_OPUS_MAX_BYTES, MIC_SAMPLE_RATE};
use cpal::{
    FromSample, I24, Sample, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use opus::{Application, Bitrate, Channels, Encoder, Signal};
use rtrb::{Consumer, Producer, RingBuffer};

const PCM_QUEUE_FRAMES: usize = 6;
const PACKET_QUEUE_FRAMES: usize = 6;
const PACKET_LIFETIME: Duration = Duration::from_millis(120);

#[derive(Debug)]
pub struct MicrophoneError(String);

impl fmt::Display for MicrophoneError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for MicrophoneError {}

pub struct MicrophonePacket {
    bytes: [u8; MIC_OPUS_MAX_BYTES],
    length: usize,
    encoded_at: Instant,
}

impl MicrophonePacket {
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes[..self.length]
    }
}

pub struct Microphone {
    #[cfg(target_os = "macos")]
    endpoint: cpal::DeviceId,
    capture: Option<Stream>,
    encoder: Option<JoinHandle<()>>,
    state: Arc<CaptureState>,
    packets: Receiver<MicrophonePacket>,
}

impl Microphone {
    /// Opening the input device is explicit. Dropping this object stops capture and joins
    /// the encoder before the next session can start a new microphone run.
    pub fn start() -> Result<Self, MicrophoneError> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| MicrophoneError("No default microphone.".to_owned()))?;
        #[cfg(target_os = "macos")]
        let endpoint = device.id().map_err(|e| MicrophoneError(e.to_string()))?;
        let default = device.default_input_config().map_err(|error| {
            MicrophoneError(format!("Could not read the microphone format: {error}"))
        })?;
        // Core Audio shares the device format with other apps. Keep its
        // native rate and let MonoConverter resample for the wire.
        #[cfg(target_os = "macos")]
        let preferred = None;
        #[cfg(windows)]
        let preferred = device.supported_input_configs().ok().and_then(|configs| {
            configs
                .filter(|config| config.channels() > 0 && config.channels() <= 32)
                .filter(|config| supported(config.sample_format()))
                .filter_map(|config| config.try_with_sample_rate(MIC_SAMPLE_RATE))
                .max_by_key(|config| {
                    (
                        config.channels() == crate::MIC_CHANNELS,
                        config.channels() == default.channels(),
                        config.sample_format() == SampleFormat::F32,
                    )
                })
        });
        let selected = preferred.unwrap_or(default);
        let config = selected.config();

        if !(1..=32).contains(&config.channels) || !(8_000..=768_000).contains(&config.sample_rate)
        {
            return Err(MicrophoneError("Unsupported microphone format.".to_owned()));
        }

        let state = Arc::new(CaptureState::default());
        let encoding = opus_encoder().map_err(|error| {
            MicrophoneError(format!(
                "Could not configure the Opus microphone encoder: {error}"
            ))
        })?;
        let (pcm, consumer) = RingBuffer::new(PCM_QUEUE_FRAMES * MIC_FRAME_SAMPLES);
        let capture = match selected.sample_format() {
            SampleFormat::F32 => open_capture::<f32>(&device, &config, pcm, state.clone()),
            SampleFormat::I16 => open_capture::<i16>(&device, &config, pcm, state.clone()),
            SampleFormat::I24 => open_capture::<I24>(&device, &config, pcm, state.clone()),
            SampleFormat::I32 => open_capture::<i32>(&device, &config, pcm, state.clone()),
            SampleFormat::U8 => open_capture::<u8>(&device, &config, pcm, state.clone()),
            SampleFormat::U16 => open_capture::<u16>(&device, &config, pcm, state.clone()),
            format => Err(MicrophoneError(format!(
                "Unsupported microphone sample format: {format}"
            ))),
        }?;
        let (publisher, packets) = mpsc::sync_channel(PACKET_QUEUE_FRAMES);
        state.running.store(true, Ordering::Release);
        capture
            .play()
            .map_err(|error| MicrophoneError(format!("Could not start the microphone: {error}")))?;
        let capture_state = state.clone();
        let encoder = thread::Builder::new()
            .name(String::from("terndock-microphone"))
            .spawn(move || encode_packets(encoding, consumer, publisher, &capture_state))
            .map_err(|error| {
                MicrophoneError(format!(
                    "Could not create the microphone encoder thread: {error}"
                ))
            })?;
        Ok(Self {
            #[cfg(target_os = "macos")]
            endpoint,
            capture: Some(capture),
            encoder: Some(encoder),
            state,
            packets,
        })
    }

    pub fn is_running(&self) -> bool {
        self.state.running.load(Ordering::Acquire)
    }

    #[cfg(target_os = "macos")]
    pub fn is_default_device(&self) -> bool {
        cpal::default_host()
            .default_input_device()
            .and_then(|device| device.id().ok())
            .is_some_and(|id| id == self.endpoint)
    }

    /// Consume only fresh packets from this explicit capture run. Call on the connection
    /// owner thread. The iterator never waits for the capture or encoder thread.
    pub fn drain(&self) -> impl Iterator<Item = MicrophonePacket> + '_ {
        self.packets
            .try_iter()
            .filter(|packet| self.is_running() && packet.encoded_at.elapsed() <= PACKET_LIFETIME)
    }

    pub fn take_error(&self) -> Option<String> {
        self.state
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    pub fn stop(&mut self) {
        self.state.running.store(false, Ordering::Release);
        self.capture.take();
        if let Some(encoder) = self.encoder.take() {
            encoder.thread().unpark();
            let _ = encoder.join();
        }
        self.packets.try_iter().for_each(drop);
    }
}

impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop();
    }
}

#[derive(Default)]
struct CaptureState {
    running: AtomicBool,
    error: Mutex<Option<String>>,
}

impl CaptureState {
    fn fail(&self, message: String) {
        *self
            .error
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(message);
        self.running.store(false, Ordering::Release);
    }
}

#[cfg(windows)]
fn supported(format: SampleFormat) -> bool {
    matches!(
        format,
        SampleFormat::F32
            | SampleFormat::I16
            | SampleFormat::I24
            | SampleFormat::I32
            | SampleFormat::U8
            | SampleFormat::U16
    )
}

fn opus_encoder() -> opus::Result<Encoder> {
    let mut encoder = Encoder::new(MIC_SAMPLE_RATE, Channels::Mono, Application::Voip)?;
    encoder.set_bitrate(Bitrate::Bits(MIC_BITRATE as i32))?;
    encoder.set_vbr(false)?;
    encoder.set_signal(Signal::Voice)?;
    Ok(encoder)
}

fn open_capture<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut producer: Producer<f32>,
    state: Arc<CaptureState>,
) -> Result<Stream, MicrophoneError>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = usize::from(config.channels);
    let mut converter = MonoConverter::new(config.sample_rate);
    let failure = state.clone();
    let mut scratch = [0.0; 256];
    device
        .build_input_stream(
            config,
            move |input: &[T], _| {
                if !state.running.load(Ordering::Acquire) {
                    return;
                }
                let mut used = 0;
                converter.push(input, channels, |sample| {
                    scratch[used] = sample;
                    used += 1;
                    if used == scratch.len() {
                        let _ = producer.push_entire_slice(&scratch);
                        used = 0;
                    }
                });
                if used > 0 {
                    let _ = producer.push_entire_slice(&scratch[..used]);
                }
            },
            move |error| failure.fail(format!("Microphone: {error}")),
            Some(Duration::from_secs(2)),
        )
        .map_err(|error| MicrophoneError(format!("Could not open the microphone: {error}")))
}

struct MonoConverter {
    input_rate: u32,
    previous: f32,
    phase: Option<u32>,
}

impl MonoConverter {
    fn new(input_rate: u32) -> Self {
        Self {
            input_rate,
            previous: 0.0,
            phase: None,
        }
    }

    fn push<T: Sample>(&mut self, input: &[T], channels: usize, mut emit: impl FnMut(f32))
    where
        f32: FromSample<T>,
    {
        for frame in input.chunks_exact(channels) {
            let current = frame
                .iter()
                .map(|sample| f32::from_sample(*sample))
                .sum::<f32>()
                / channels as f32;
            let current = if current.is_finite() {
                current.clamp(-1.0, 1.0)
            } else {
                0.0
            };
            if self.input_rate == MIC_SAMPLE_RATE {
                emit(current);
                continue;
            }
            if let Some(mut phase) = self.phase {
                while phase <= MIC_SAMPLE_RATE {
                    let fraction = phase as f32 / MIC_SAMPLE_RATE as f32;
                    emit(self.previous + (current - self.previous) * fraction);
                    phase += self.input_rate;
                }
                self.phase = Some(phase - MIC_SAMPLE_RATE);
            } else {
                emit(current);
                self.phase = Some(self.input_rate);
            }
            self.previous = current;
        }
    }
}

fn pop_live_pcm(consumer: &mut Consumer<f32>, frame: &mut [f32; MIC_FRAME_SAMPLES]) -> bool {
    let queued_frames = consumer.slots() / MIC_FRAME_SAMPLES;
    if queued_frames > 4
        && let Ok(old) = consumer.read_chunk((queued_frames - 2) * MIC_FRAME_SAMPLES)
    {
        old.commit_all();
    }
    consumer.pop_entire_slice(frame).is_ok()
}

fn encode_packets(
    mut encoder: Encoder,
    mut consumer: Consumer<f32>,
    publish: SyncSender<MicrophonePacket>,
    state: &CaptureState,
) {
    let mut frame = [0.0; MIC_FRAME_SAMPLES];
    while state.running.load(Ordering::Acquire) {
        if !pop_live_pcm(&mut consumer, &mut frame) {
            thread::park_timeout(Duration::from_millis(4));
            continue;
        }
        let mut packet = MicrophonePacket {
            bytes: [0; MIC_OPUS_MAX_BYTES],
            length: 0,
            encoded_at: Instant::now(),
        };
        match encoder.encode_float(&frame, &mut packet.bytes) {
            Ok(length) => packet.length = length,
            Err(error) => {
                state.fail(format!("Could not encode the microphone frame: {error}"));
                break;
            }
        }
        match publish.try_send(packet) {
            Ok(()) | Err(TrySendError::Full(_)) => {}
            Err(TrySendError::Disconnected(_)) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stereo_input_is_mixed_to_mono_and_non_finite_samples_become_silence() {
        let mut conversion = MonoConverter::new(MIC_SAMPLE_RATE);
        let mut mono = Vec::new();
        conversion.push(&[1.0_f32, 0.5, 0.5, -0.5, f32::NAN, 1.0], 2, |sample| {
            mono.push(sample);
        });
        assert_eq!(mono, [0.75, 0.0, 0.0]);
    }

    #[test]
    fn microphone_resampling_keeps_fractional_phase_across_wasapi_callbacks() {
        let samples: Vec<_> = (0..882).map(|index| index as f32 / 882.0).collect();
        let mut split_converter = MonoConverter::new(44_100);
        let mut split = Vec::new();
        split_converter.push(&samples[..220], 1, |n| split.push(n));
        split_converter.push(&samples[220..], 1, |n| split.push(n));
        let mut whole = Vec::new();
        MonoConverter::new(44_100).push(&samples, 1, |n| whole.push(n));
        assert_eq!(split, whole);
        assert_eq!(whole.len(), MIC_FRAME_SAMPLES - 1);
    }

    #[test]
    fn microphone_opus_is_mono_64kbps_with_twenty_millisecond_frames() {
        let mut encoder = opus_encoder().unwrap();
        let frame = std::array::from_fn::<f32, MIC_FRAME_SAMPLES, _>(|position| {
            (position as f32 * 0.06).sin() * 0.4
        });
        let mut packet = [0; MIC_OPUS_MAX_BYTES];
        let size = encoder.encode_float(&frame, &mut packet).unwrap();
        assert_eq!(size, 160);
        let mut decoder = opus::Decoder::new(MIC_SAMPLE_RATE, Channels::Mono).unwrap();
        let mut pcm = [0.0; MIC_FRAME_SAMPLES];
        assert_eq!(
            decoder
                .decode_float(&packet[..size], &mut pcm, false)
                .unwrap(),
            MIC_FRAME_SAMPLES
        );
        assert!(pcm.iter().any(|sample| sample.abs() > 0.05));
    }

    #[test]
    fn encoder_drops_the_oldest_backlog_before_producing_a_packet() {
        let (mut producer, mut consumer) = RingBuffer::new(PCM_QUEUE_FRAMES * MIC_FRAME_SAMPLES);
        for index in 0..PCM_QUEUE_FRAMES {
            producer
                .push_entire_slice(&[index as f32; MIC_FRAME_SAMPLES])
                .unwrap();
        }
        let mut frame = [0.0; MIC_FRAME_SAMPLES];
        assert!(pop_live_pcm(&mut consumer, &mut frame));
        assert_eq!(frame, [4.0; MIC_FRAME_SAMPLES]);
        assert_eq!(consumer.slots(), MIC_FRAME_SAMPLES);
    }
}
