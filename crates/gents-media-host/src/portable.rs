use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{
    FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig, SupportedStreamConfig,
};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction};

use crate::mic::Feed;
use crate::speaker::Render;

/// Device-rate frames converted per pass, preallocated so the output callback
/// never allocates.
const RENDER_FRAMES: usize = 256;

/// The default microphone and speaker as two CPAL streams. This platform
/// offers no echo cancellation.
pub struct Device {
    input: cpal::Device,
    input_config: SupportedStreamConfig,
    failed: Arc<AtomicBool>,
    streams: Option<(Stream, Stream)>,
}

impl Device {
    pub fn open(_echo_cancellation: bool) -> Result<Self> {
        let input = cpal::default_host()
            .default_input_device()
            .context("No microphone is available. Connect one and start voice again.")?;
        let input_config = input.default_input_config()?;
        anyhow::ensure!(
            input_config.channels() > 0,
            "The microphone reports no audio channels."
        );
        Ok(Self {
            input,
            input_config,
            failed: Arc::new(AtomicBool::new(false)),
            streams: None,
        })
    }

    pub fn echo_cancellation(&self) -> bool {
        false
    }

    pub fn input_rate(&self) -> u32 {
        self.input_config.sample_rate()
    }

    pub fn start(
        &mut self,
        feed: Feed,
        render: Arc<Mutex<Render>>,
        playback_rate: u32,
    ) -> Result<()> {
        let output = cpal::default_host()
            .default_output_device()
            .context("No speaker is available. Connect one and start voice again.")?;
        let output_config = output.default_output_config()?;
        anyhow::ensure!(
            output_config.channels() > 0,
            "The speaker reports no audio channels."
        );
        let voice = Voice::new(render, playback_rate, output_config.sample_rate())?;
        let input_stream = match self.input_config.sample_format() {
            SampleFormat::F32 => self.input_stream::<f32>(feed)?,
            SampleFormat::I16 => self.input_stream::<i16>(feed)?,
            SampleFormat::I32 => self.input_stream::<i32>(feed)?,
            SampleFormat::U16 => self.input_stream::<u16>(feed)?,
            _ => bail!("The microphone's sample format is unsupported."),
        };
        let config = output_config.config();
        let output_stream = match output_config.sample_format() {
            SampleFormat::F32 => output_stream::<f32>(&output, config, voice, &self.failed)?,
            SampleFormat::I16 => output_stream::<i16>(&output, config, voice, &self.failed)?,
            SampleFormat::I32 => output_stream::<i32>(&output, config, voice, &self.failed)?,
            SampleFormat::U16 => output_stream::<u16>(&output, config, voice, &self.failed)?,
            _ => bail!("The speaker's sample format is unsupported."),
        };
        input_stream
            .play()
            .context("Cannot start the microphone. Check microphone permission.")?;
        output_stream.play().context("Cannot start the speaker.")?;
        self.streams = Some((input_stream, output_stream));
        Ok(())
    }

    pub fn running(&self) -> bool {
        !self.failed.load(Ordering::Acquire)
    }

    /// CPAL receives a finite initialization wait so supported backends need not
    /// wait indefinitely for the device; CPAL does not guarantee every backend honors it.
    fn input_stream<T>(&self, mut feed: Feed) -> Result<Stream>
    where
        T: SizedSample,
        f32: FromSample<T>,
    {
        let channels = usize::from(self.input_config.channels());
        let failed = self.failed.clone();
        Ok(self.input.build_input_stream(
            self.input_config.config(),
            move |data: &[T], _| {
                feed.push(data.chunks_exact(channels).map(|frame| {
                    frame
                        .iter()
                        .map(|value| f32::from_sample(*value))
                        .sum::<f32>()
                        / channels as f32
                }));
            },
            move |_| failed.store(true, Ordering::Release),
            Some(Duration::from_secs(5)),
        )?)
    }
}

/// The speech queue at the device's rate.
struct Voice {
    render: Arc<Mutex<Render>>,
    resampler: Option<Async<f32>>,
    input: Vec<f32>,
    output: Vec<f32>,
    ready: usize,
    taken: usize,
}

impl Voice {
    fn new(render: Arc<Mutex<Render>>, playback_rate: u32, device_rate: u32) -> Result<Self> {
        let resampler = (playback_rate != device_rate)
            .then(|| {
                Async::<f32>::new_sinc(
                    f64::from(device_rate) / f64::from(playback_rate),
                    1.0,
                    &SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2),
                    RENDER_FRAMES,
                    1,
                    FixedAsync::Output,
                )
            })
            .transpose()
            .context("Speech cannot be converted to the speaker's sample rate.")?;
        let input = vec![
            0.0;
            resampler
                .as_ref()
                .map_or(RENDER_FRAMES, Resampler::input_frames_max)
        ];
        Ok(Self {
            render,
            resampler,
            input,
            output: vec![0.0; RENDER_FRAMES],
            ready: 0,
            taken: 0,
        })
    }

    /// Runs on the device's real-time thread: it never waits on a lock and
    /// never allocates.
    fn next(&mut self) -> f32 {
        if self.taken == self.ready {
            self.ready = match self.resampler.as_mut() {
                None => {
                    fill(&self.render, &mut self.output);
                    self.output.len()
                }
                Some(resampler) => {
                    let needed = resampler.input_frames_next();
                    fill(&self.render, &mut self.input[..needed]);
                    let room = self.output.len();
                    match (
                        InterleavedSlice::new(&self.input[..needed], 1, needed),
                        InterleavedSlice::new_mut(&mut self.output, 1, room),
                    ) {
                        (Ok(input), Ok(mut output)) => resampler
                            .process_into_buffer(&input, &mut output, None)
                            .map_or(0, |(_, produced)| produced),
                        _ => 0,
                    }
                }
            };
            self.taken = 0;
            if self.ready == 0 {
                return 0.0;
            }
        }
        self.taken += 1;
        self.output[self.taken - 1]
    }
}

/// Silence while another device's stream still holds the queue.
fn fill(render: &Mutex<Render>, output: &mut [f32]) {
    match render.try_lock() {
        Ok(mut render) => render.fill(output),
        Err(_) => output.fill(0.0),
    }
}

fn output_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut voice: Voice,
    failed: &Arc<AtomicBool>,
) -> Result<Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let failed = failed.clone();
    Ok(device.build_output_stream(
        config,
        move |data: &mut [T], _| {
            for frame in data.chunks_exact_mut(channels) {
                frame.fill(T::from_sample(voice.next()));
            }
        },
        move |_| failed.store(true, Ordering::Release),
        Some(Duration::from_secs(5)),
    )?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_queued_at_the_playback_rate_plays_at_the_device_rate() {
        let (mut speaker, render) = crate::speaker::queue(24_000);
        let tone: Vec<f32> = (0..24_000)
            .map(|index| (2.0 * std::f32::consts::PI * 440.0 * index as f32 / 24_000.0).sin() * 0.5)
            .collect();
        speaker.speak("a".into(), &tone, true).unwrap();
        let mut voice = Voice::new(Arc::new(Mutex::new(render)), 24_000, 48_000).unwrap();
        let played: Vec<f32> = (0..49_000).map(|_| voice.next()).collect();
        assert_eq!(speaker.spoken(), ["a"]);
        let peak = played[2_000..46_000]
            .iter()
            .fold(0.0_f32, |peak, value| peak.max(value.abs()));
        assert!((0.47..=0.53).contains(&peak), "{peak}");
        let crossings = played[2_000..46_000]
            .windows(2)
            .filter(|pair| pair[0] < 0.0 && pair[1] >= 0.0)
            .count();
        assert!((400..=420).contains(&crossings), "{crossings}");
    }
}
