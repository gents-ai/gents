use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use rubato::audioadapter_buffers::direct::InterleavedSlice;
use rubato::{Async, FixedAsync, Resampler, SincInterpolationParameters, WindowFunction};

use gents_protocol::client_media::FRAME_MILLIS;

/// Microphone audio waiting for the framer, bounded to this many seconds.
const BUFFERED_SECONDS: usize = 2;

/// The device side of the microphone queue.
pub struct Feed {
    producer: rtrb::Producer<f32>,
    overrun: Arc<AtomicBool>,
}

/// The client side of the microphone queue: device-rate audio in, frames of
/// `FRAME_MILLIS` at the capture rate out.
pub struct Framer {
    consumer: rtrb::Consumer<f32>,
    overrun: Arc<AtomicBool>,
    resampler: Option<Async<f32>>,
    input: Vec<f32>,
    output: Vec<f32>,
    pending: Vec<i16>,
    frame: usize,
}

pub fn queue(device_rate: u32, capture_rate: u32) -> Result<(Feed, Framer)> {
    ensure!(
        (8_000..=192_000).contains(&device_rate),
        "The microphone's sample rate is unsupported."
    );
    let (producer, consumer) = rtrb::RingBuffer::new(device_rate as usize * BUFFERED_SECONDS);
    let overrun = Arc::new(AtomicBool::new(false));
    let chunk = (device_rate / 100) as usize;
    let resampler = (device_rate != capture_rate)
        .then(|| {
            Async::<f32>::new_sinc(
                f64::from(capture_rate) / f64::from(device_rate),
                1.0,
                &SincInterpolationParameters::new(128, WindowFunction::BlackmanHarris2),
                chunk,
                1,
                FixedAsync::Input,
            )
        })
        .transpose()
        .context("The microphone's sample rate cannot be converted.")?;
    let output = vec![0.0; resampler.as_ref().map_or(0, Resampler::output_frames_max)];
    let frame = (capture_rate * FRAME_MILLIS / 1000) as usize;
    Ok((
        Feed {
            producer,
            overrun: overrun.clone(),
        },
        Framer {
            consumer,
            overrun,
            resampler,
            input: Vec::with_capacity(chunk),
            output,
            pending: Vec::with_capacity(frame * 2),
            frame,
        },
    ))
}

impl Feed {
    /// Runs on the device's real-time thread: it neither locks nor allocates.
    /// Audio the framer has not kept up with is dropped and reported.
    pub fn push(&mut self, samples: impl ExactSizeIterator<Item = f32>) {
        match self.producer.write_chunk_uninit(samples.len()) {
            Ok(chunk) => {
                chunk.fill_from_iter(samples);
            }
            Err(_) => self.overrun.store(true, Ordering::Release),
        }
    }
}

impl Framer {
    /// Moves everything the device has delivered into whole frames.
    pub fn frames(&mut self, mut emit: impl FnMut(&[i16]) -> Result<()>) -> Result<()> {
        ensure!(
            !self.overrun.load(Ordering::Acquire),
            "Microphone audio was lost because Gents fell behind. Start voice again."
        );
        let available = self.consumer.slots();
        let chunk = self.consumer.read_chunk(available)?;
        let (first, second) = chunk.as_slices();
        match self.resampler.as_mut() {
            None => self
                .pending
                .extend(first.iter().chain(second).map(|value| pcm(*value))),
            Some(resampler) => {
                for value in first.iter().chain(second) {
                    self.input.push(*value);
                    if self.input.len() == resampler.input_frames_next() {
                        let frames = self.input.len();
                        let room = self.output.len();
                        let (_, produced) = resampler.process_into_buffer(
                            &InterleavedSlice::new(&self.input, 1, frames)?,
                            &mut InterleavedSlice::new_mut(&mut self.output, 1, room)?,
                            None,
                        )?;
                        self.pending
                            .extend(self.output[..produced].iter().map(|value| pcm(*value)));
                        self.input.clear();
                    }
                }
            }
        }
        chunk.commit_all();
        let whole = self.pending.len() / self.frame * self.frame;
        for frame in self.pending[..whole].chunks_exact(self.frame) {
            emit(frame)?;
        }
        self.pending.drain(..whole);
        Ok(())
    }
}

fn pcm(value: f32) -> i16 {
    (value.clamp(-1.0, 1.0) * f32::from(i16::MAX)) as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collect(framer: &mut Framer) -> Vec<Vec<i16>> {
        let mut frames = Vec::new();
        framer
            .frames(|frame| {
                frames.push(frame.to_vec());
                Ok(())
            })
            .unwrap();
        frames
    }

    #[test]
    fn same_rate_audio_leaves_in_whole_frames_and_keeps_the_remainder() {
        let (mut feed, mut framer) = queue(16_000, 16_000).unwrap();
        feed.push(std::iter::repeat_n(0.5, 500));
        let frames = collect(&mut framer);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0], vec![16383; 320]);
        feed.push(std::iter::repeat_n(-1.0, 140));
        let frames = collect(&mut framer);
        assert_eq!(frames.len(), 1);
        assert_eq!(&frames[0][..180], &[16383; 180][..]);
        assert_eq!(&frames[0][180..], &[-i16::MAX; 140][..]);
    }

    #[test]
    fn resampling_keeps_the_capture_rate_and_a_tone_below_its_band_limit() {
        let (mut feed, mut framer) = queue(48_000, 16_000).unwrap();
        let tone = |index: usize| {
            (2.0 * std::f32::consts::PI * 440.0 * index as f32 / 48_000.0).sin() * 0.5
        };
        feed.push((0..48_000).map(tone));
        let samples: Vec<i16> = collect(&mut framer).concat();
        assert!(
            (15_000..=16_000).contains(&samples.len()),
            "{}",
            samples.len()
        );
        let settled = &samples[1_000..];
        let peak = settled
            .iter()
            .map(|value| value.unsigned_abs())
            .max()
            .unwrap();
        assert!((15_500..=17_300).contains(&peak), "{peak}");
    }

    #[test]
    fn a_tone_above_the_capture_band_is_filtered_out() {
        let (mut feed, mut framer) = queue(48_000, 16_000).unwrap();
        let tone = |index: usize| {
            (2.0 * std::f32::consts::PI * 12_000.0 * index as f32 / 48_000.0).sin() * 0.5
        };
        feed.push((0..48_000).map(tone));
        let samples: Vec<i16> = collect(&mut framer).concat();
        let peak = samples[1_000..]
            .iter()
            .map(|value| value.unsigned_abs())
            .max()
            .unwrap();
        assert!(peak < 200, "{peak}");
    }

    #[test]
    fn audio_the_framer_could_not_keep_is_reported() {
        let (mut feed, mut framer) = queue(8_000, 8_000).unwrap();
        feed.push(std::iter::repeat_n(0.0, 8_000 * BUFFERED_SECONDS + 1));
        assert!(framer.frames(|_| Ok(())).is_err());
    }
}
