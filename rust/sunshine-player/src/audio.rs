use std::{
    error::Error,
    fmt,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
    time::Duration,
};

use cpal::{
    FromSample, I24, SampleFormat, SizedSample, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use deskferry_stream::AudioConfig;
use opus::MSDecoder;
use rtrb::{Consumer, Producer, RingBuffer};

const MAX_INPUT_CHANNELS: usize = 8;
const MAX_OUTPUT_CHANNELS: usize = 32;
const MAX_OPUS_PACKET_MS: u32 = 120;
const BUFFER_MS: u32 = 80;
const CATCH_UP_MS: u32 = 45;
const TARGET_DELAY_MS: u32 = 25;

#[derive(Debug)]
pub struct AudioError(String);

impl fmt::Display for AudioError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl Error for AudioError {}

pub struct AudioOutput {
    active: Mutex<Option<Playback>>,
    controls: Arc<Controls>,
}

impl Default for AudioOutput {
    fn default() -> Self {
        Self {
            active: Mutex::new(None),
            controls: Arc::new(Controls {
                muted: AtomicBool::new(false),
                volume: AtomicU32::new(1.0_f32.to_bits()),
                error: Mutex::new(None),
            }),
        }
    }
}

impl AudioOutput {
    /// Opens playback for the session selected by the UI. Once it is open, packets and
    /// cleanup from other views cannot affect this endpoint.
    pub fn setup(&self, owner: u64, config: &AudioConfig) -> Result<(), AudioError> {
        let mut active = lock(&self.active);
        let playback = Playback::open(owner, config, self.controls.clone())?;
        let previous = active.replace(playback);
        drop(active);
        drop(previous);
        Ok(())
    }

    /// Called by Moonlight's audio decoder thread. An empty packet requests Opus loss concealment.
    pub fn submit(&self, owner: u64, packet: &[u8]) -> Result<(), AudioError> {
        let mut active = lock(&self.active);
        if let Some(playback) = active.as_mut().filter(|current| current.owner == owner) {
            playback.decode(packet)?;
        }
        Ok(())
    }

    pub fn stop(&self, owner: u64) {
        let mut active = lock(&self.active);
        if active
            .as_ref()
            .is_some_and(|current| current.owner == owner)
        {
            let previous = active.take();
            drop(active);
            drop(previous);
        }
    }

    pub fn set_muted(&self, muted: bool) {
        self.controls.muted.store(muted, Ordering::Relaxed);
    }

    pub fn set_volume(&self, volume: f32) {
        if volume.is_finite() {
            self.controls
                .volume
                .store(volume.clamp(0.0, 1.0).to_bits(), Ordering::Relaxed);
        }
    }

    pub fn take_error(&self) -> Option<String> {
        lock(&self.controls.error).take()
    }
}

struct Controls {
    muted: AtomicBool,
    volume: AtomicU32,
    error: Mutex<Option<String>>,
}

impl Controls {
    fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            return 0.0;
        }
        f32::from_bits(self.volume.load(Ordering::Relaxed))
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct Playback {
    owner: u64,
    _stream: Stream,
    decoder: MSDecoder,
    input_channels: usize,
    conceal_samples: usize,
    decoded: Vec<f32>,
    converted: Vec<f32>,
    conversion: PcmConversion,
    samples: Producer<f32>,
}

impl Playback {
    fn open(owner: u64, config: &AudioConfig, controls: Arc<Controls>) -> Result<Self, AudioError> {
        let input_channels = usize::from(config.channels);
        let largest_packet = frames_in_ms(config.sample_rate, MAX_OPUS_PACKET_MS);
        if !(1..=MAX_INPUT_CHANNELS).contains(&input_channels)
            || config.mapping.len() != input_channels
            || !matches!(
                config.sample_rate,
                8_000 | 12_000 | 16_000 | 24_000 | 48_000
            )
            || config.samples_per_frame == 0
            || config.samples_per_frame as usize > largest_packet
        {
            return Err(AudioError(
                "Unsupported Opus stream configuration.".to_string(),
            ));
        }
        let decoder = MSDecoder::new(
            config.sample_rate,
            config.streams,
            config.coupled_streams,
            &config.mapping,
        )
        .map_err(|error| AudioError(format!("Could not create Opus decoder: {error}")))?;

        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| AudioError("Windows has no default audio output.".to_string()))?;
        let preferred = device.supported_output_configs().ok().and_then(|configs| {
            configs
                .filter(|range| range.channels() == u16::from(config.channels))
                .filter_map(|range| range.try_with_sample_rate(config.sample_rate))
                .max_by_key(|format| format.sample_format() == SampleFormat::F32)
        });
        let selected = match preferred {
            Some(selected) => selected,
            None => device.default_output_config().map_err(|error| {
                AudioError(format!("Could not read the Windows audio format: {error}"))
            })?,
        };
        let stream_config = selected.config();
        let output_channels = usize::from(stream_config.channels);
        if !(1..=MAX_OUTPUT_CHANNELS).contains(&output_channels)
            || !(8_000..=768_000).contains(&stream_config.sample_rate)
        {
            return Err(AudioError(
                "Unsupported Windows audio output format.".to_string(),
            ));
        }

        let (samples, consumer) =
            RingBuffer::new(frames_in_ms(stream_config.sample_rate, BUFFER_MS) * output_channels);
        let stream = match selected.sample_format() {
            SampleFormat::F32 => open_stream::<f32>(&device, &stream_config, consumer, controls),
            SampleFormat::I16 => open_stream::<i16>(&device, &stream_config, consumer, controls),
            SampleFormat::I24 => open_stream::<I24>(&device, &stream_config, consumer, controls),
            SampleFormat::I32 => open_stream::<i32>(&device, &stream_config, consumer, controls),
            SampleFormat::U8 => open_stream::<u8>(&device, &stream_config, consumer, controls),
            SampleFormat::U16 => open_stream::<u16>(&device, &stream_config, consumer, controls),
            format => Err(AudioError(format!(
                "Unsupported Windows sample format: {format}"
            ))),
        }?;
        stream.play().map_err(|error| {
            AudioError(format!("Could not start Windows audio playback: {error}"))
        })?;

        Ok(Self {
            owner,
            _stream: stream,
            decoder,
            input_channels,
            conceal_samples: config.samples_per_frame as usize * input_channels,
            decoded: vec![0.0; largest_packet * input_channels],
            converted: Vec::with_capacity(
                (frames_in_ms(stream_config.sample_rate, MAX_OPUS_PACKET_MS) + 2) * output_channels,
            ),
            conversion: PcmConversion::new(
                config.sample_rate,
                stream_config.sample_rate,
                output_channels,
            ),
            samples,
        })
    }

    fn decode(&mut self, packet: &[u8]) -> Result<(), AudioError> {
        let decode_buffer = if packet.is_empty() {
            &mut self.decoded[..self.conceal_samples]
        } else {
            &mut self.decoded
        };
        let frames = self
            .decoder
            .decode_float(packet, decode_buffer, false)
            .map_err(|error| AudioError(format!("Opus packet could not be decoded: {error}")))?;
        let pcm = &decode_buffer[..frames * self.input_channels];
        let samples = if self.conversion.is_identity(self.input_channels) {
            pcm
        } else {
            self.conversion
                .convert(pcm, self.input_channels, &mut self.converted);
            &self.converted
        };

        // Drop an entire packet if the endpoint falls behind. The consumer will
        // trim the oldest queued frames on its next callback.
        let _ = self.samples.push_entire_slice(samples);
        Ok(())
    }
}

fn open_stream<T>(
    device: &cpal::Device,
    config: &StreamConfig,
    mut consumer: Consumer<f32>,
    controls: Arc<Controls>,
) -> Result<Stream, AudioError>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let catch_up = frames_in_ms(config.sample_rate, CATCH_UP_MS) * channels;
    let target_delay = frames_in_ms(config.sample_rate, TARGET_DELAY_MS) * channels;
    let error_controls = controls.clone();
    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| {
                render(
                    &mut consumer,
                    output,
                    channels,
                    catch_up,
                    target_delay,
                    controls.gain(),
                );
            },
            move |error| {
                *lock(&error_controls.error) = Some(format!("Windows audio output: {error}"));
            },
            Some(Duration::from_secs(2)),
        )
        .map_err(|error| AudioError(format!("Could not open Windows audio output: {error}")))
}

fn frames_in_ms(rate: u32, milliseconds: u32) -> usize {
    (u64::from(rate) * u64::from(milliseconds)).div_ceil(1000) as usize
}

fn render<T: SizedSample + FromSample<f32>>(
    consumer: &mut Consumer<f32>,
    output: &mut [T],
    channels: usize,
    catch_up: usize,
    target_delay: usize,
    gain: f32,
) {
    let queued = consumer.slots();
    if queued > catch_up
        && let Ok(old) = consumer.read_chunk(queued - target_delay)
    {
        old.commit_all();
    }
    let available = consumer.slots().min(output.len()) / channels * channels;
    let Ok(chunk) = consumer.read_chunk(available) else {
        output.fill(T::EQUILIBRIUM);
        return;
    };
    let (first, second) = chunk.as_slices();
    for (index, value) in first.iter().chain(second).enumerate() {
        output[index] = T::from_sample((value * gain).clamp(-1.0, 1.0));
    }
    chunk.commit_all();
    output[available..].fill(T::EQUILIBRIUM);
}

struct PcmConversion {
    input_rate: u32,
    output_rate: u32,
    output_channels: usize,
    previous: [f32; MAX_OUTPUT_CHANNELS],
    phase: Option<u32>,
}

impl PcmConversion {
    fn new(input_rate: u32, output_rate: u32, output_channels: usize) -> Self {
        Self {
            input_rate,
            output_rate,
            output_channels,
            previous: [0.0; MAX_OUTPUT_CHANNELS],
            phase: None,
        }
    }

    fn is_identity(&self, input_channels: usize) -> bool {
        self.input_rate == self.output_rate && input_channels == self.output_channels
    }

    fn convert(&mut self, input: &[f32], channels: usize, output: &mut Vec<f32>) {
        output.clear();
        let mut current = [0.0; MAX_OUTPUT_CHANNELS];
        let dims = self.output_channels;
        for frame in input.chunks_exact(channels) {
            mix_frame(frame, &mut current[..dims]);
            if self.input_rate == self.output_rate {
                output.extend_from_slice(&current[..dims]);
                continue;
            }

            if let Some(mut phase) = self.phase {
                while phase <= self.output_rate {
                    let fraction = phase as f32 / self.output_rate as f32;
                    for (before, after) in self.previous[..dims].iter().zip(&current[..dims]) {
                        output.push(before + (after - before) * fraction);
                    }
                    phase += self.input_rate;
                }
                self.phase = Some(phase - self.output_rate);
            } else {
                output.extend_from_slice(&current[..dims]);
                self.phase = Some(self.input_rate);
            }
            self.previous[..dims].copy_from_slice(&current[..dims]);
        }
    }
}

fn mix_frame(input: &[f32], output: &mut [f32]) {
    if input.len() == 1 {
        output[0] = input[0];
        if output.len() > 1 {
            output[1] = input[0];
        }
        return;
    }

    if output.len() <= 2 && input.len() > output.len() {
        // GameStream/SDL channel order is FL, FR, center, LFE, rear L/R, and then side L/R.
        // Keep LFE out of the fold-down and reduce gain when combining several speakers.
        let center = if input.len() >= 6 {
            input[2] * 0.3
        } else {
            0.0
        };
        let mut left = input[0] + center;
        let mut right = input[1] + center;
        let surround = if input.len() >= 6 {
            &input[4..]
        } else {
            &input[2..]
        };
        for [rear_left, rear_right] in surround.as_chunks::<2>().0 {
            left += rear_left * 0.25;
            right += rear_right * 0.25;
        }
        if output.len() == 1 {
            output[0] = (left + right) * 0.3;
        } else {
            output[0] = left * 0.55;
            output[1] = right * 0.55;
        }
        return;
    }

    let count = input.len().min(output.len());
    output[..count].copy_from_slice(&input[..count]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_drains_samples_even_when_muted_and_fills_underrun_with_silence() {
        let (mut producer, mut consumer) = RingBuffer::new(12);
        producer.push_entire_slice(&[0.9, 0.7]).unwrap();
        let mut output = [1.0f32; 4];
        render(&mut consumer, &mut output, 2, 10, 6, 0.0);
        assert_eq!(output, [0.0; 4]);
        assert_eq!(consumer.slots(), 0);
        producer.push_entire_slice(&[0.75, -1.0]).unwrap();
        render(&mut consumer, &mut output, 2, 10, 6, 0.5);
        assert_eq!(output, [0.375, -0.5, 0.0, 0.0]);
    }

    #[test]
    fn catch_up_drops_old_frames_without_changing_channel_alignment() {
        let (mut producer, mut consumer) = RingBuffer::new(12);
        producer
            .push_entire_slice(&[0.1, -0.1, 0.2, -0.2, 0.3, -0.3, 0.4, -0.4])
            .unwrap();
        let mut output = [0.0f32; 4];
        render(&mut consumer, &mut output, 2, 6, 4, 1.0);
        assert_eq!(output, [0.3, -0.3, 0.4, -0.4]);
    }

    #[test]
    fn resampling_is_continuous_across_packets() {
        let mut conversion = PcmConversion::new(24_000, 48_000, 2);
        let mut output = Vec::new();
        conversion.convert(&[0.0, 0.0, 1.0, -1.0], 2, &mut output);
        assert_eq!(output, [0.0, 0.0, 0.5, -0.5, 1.0, -1.0]);
        conversion.convert(&[0.5, -0.5], 2, &mut output);
        assert_eq!(output, [0.75, -0.75, 0.5, -0.5]);
    }

    #[test]
    fn surround_center_reaches_both_speakers_and_surround_keeps_its_side() {
        let mut output = [0.0; 2];
        mix_frame(&[0.0, 0.0, 1.0, 1.0, 0.0, 1.0], &mut output);
        assert!((output[0] - 0.165).abs() < 0.001);
        assert!((output[1] - 0.3025).abs() < 0.001);
    }

    #[test]
    fn opus_stereo_and_packet_loss_are_decoded_without_audio_hardware() {
        let mut encoder =
            opus::MSEncoder::new(48_000, 1, 1, &[0, 1], opus::Application::Audio).unwrap();
        let mut decoder = MSDecoder::new(48_000, 1, 1, &[0, 1]).unwrap();
        let pcm = [0.0f32; 480];
        let mut packet = [0_u8; 1500];
        let bytes = encoder.encode_float(&pcm, &mut packet).unwrap();
        let mut decoded = [0.0f32; 480];
        assert_eq!(
            decoder
                .decode_float(&packet[..bytes], &mut decoded, false)
                .unwrap(),
            240
        );
        assert_eq!(decoder.decode_float(&[], &mut decoded, false).unwrap(), 240);
    }
}
