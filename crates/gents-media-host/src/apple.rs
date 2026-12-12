use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, ensure, Context, Result};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::Bool;
use objc2::AnyThread;
use objc2_avf_audio::{
    AVAudioCommonFormat, AVAudioEngine, AVAudioFormat, AVAudioInputNode, AVAudioSinkNode,
    AVAudioSourceNode,
};
use objc2_core_audio_types::{AudioBufferList, AudioTimeStamp};

use crate::mic::Feed;
use crate::speaker::Render;

type Receive = dyn Fn(NonNull<AudioTimeStamp>, u32, NonNull<AudioBufferList>) -> i32;
type Pull = dyn Fn(NonNull<Bool>, NonNull<AudioTimeStamp>, u32, NonNull<AudioBufferList>) -> i32;

/// The microphone and speaker as one AVAudioEngine. With echo cancellation the
/// input node runs Apple's voice processing, which removes what the engine
/// plays from what the microphone hears.
pub struct Device {
    engine: Retained<AVAudioEngine>,
    input: Retained<AVAudioInputNode>,
    input_format: Retained<AVAudioFormat>,
    echo_cancellation: bool,
    nodes: Option<(Retained<AVAudioSinkNode>, Retained<AVAudioSourceNode>)>,
    blocks: Option<(RcBlock<Receive>, RcBlock<Pull>)>,
}

impl Device {
    pub fn open(echo_cancellation: bool) -> Result<Self> {
        // SAFETY: AVAudioEngine and its nodes are used only from this thread;
        // voice processing is toggled before the engine starts, as required.
        unsafe {
            let engine = AVAudioEngine::new();
            let input = engine.inputNode();
            let raw_input_format = input.outputFormatForBus(0);
            ensure!(
                raw_input_format.sampleRate() >= 1.0 && raw_input_format.channelCount() > 0,
                "No microphone is available. Connect one and start voice again."
            );
            let output_format = engine.outputNode().outputFormatForBus(0);
            ensure!(
                output_format.sampleRate() >= 1.0 && output_format.channelCount() > 0,
                "No speaker is available. Connect one and start voice again."
            );
            if echo_cancellation {
                input
                    .setVoiceProcessingEnabled_error(true)
                    .map_err(|error| {
                        anyhow!(
                            "Echo cancellation is unavailable (CoreAudio error {}).",
                            error.code()
                        )
                    })?;
            }
            let input_format = input.outputFormatForBus(0);
            validate_input_format(&input_format)?;
            Ok(Self {
                engine,
                input,
                input_format,
                echo_cancellation,
                nodes: None,
                blocks: None,
            })
        }
    }

    pub fn echo_cancellation(&self) -> bool {
        self.echo_cancellation
    }

    pub fn input_rate(&self) -> u32 {
        // SAFETY: reads a property of a format this device owns.
        unsafe { self.input_format.sampleRate() as u32 }
    }

    /// The first input channel is the microphone; with voice processing it
    /// carries the echo-cancelled signal.
    pub fn start(
        &mut self,
        feed: Feed,
        render: Arc<Mutex<Render>>,
        playback_rate: u32,
    ) -> Result<()> {
        let feed = Mutex::new(feed);
        let receive = RcBlock::new(
            move |_: NonNull<AudioTimeStamp>, frames: u32, list: NonNull<AudioBufferList>| -> i32 {
                // SAFETY: CoreAudio passes a buffer list of non-interleaved
                // float samples, valid for the duration of this call.
                let list = unsafe { list.as_ref() };
                if list.mNumberBuffers == 0 {
                    return 0;
                }
                let buffer = list.mBuffers[0];
                if buffer.mData.is_null() {
                    return 0;
                }
                let count = (frames as usize).min(buffer.mDataByteSize as usize / 4);
                // SAFETY: as above; `count` stays within the buffer's byte size.
                let samples =
                    unsafe { std::slice::from_raw_parts(buffer.mData.cast::<f32>(), count) };
                if let Ok(mut feed) = feed.try_lock() {
                    feed.push(samples.iter().copied());
                }
                0
            },
        );
        let pull = RcBlock::new(
            move |_: NonNull<Bool>,
                  _: NonNull<AudioTimeStamp>,
                  frames: u32,
                  list: NonNull<AudioBufferList>|
                  -> i32 {
                // SAFETY: CoreAudio passes the mono float buffer this node
                // renders into, valid and writable for the duration of this call.
                let list = unsafe { list.as_ref() };
                if list.mNumberBuffers == 0 {
                    return 0;
                }
                let buffer = list.mBuffers[0];
                if buffer.mData.is_null() {
                    return 0;
                }
                let count = (frames as usize).min(buffer.mDataByteSize as usize / 4);
                // SAFETY: as above; `count` stays within the buffer's byte size.
                let output =
                    unsafe { std::slice::from_raw_parts_mut(buffer.mData.cast::<f32>(), count) };
                if let Ok(mut render) = render.try_lock() {
                    render.fill(output);
                } else {
                    output.fill(0.0);
                }
                0
            },
        );
        // SAFETY: the blocks outlive the nodes holding them, as `self` keeps
        // both until the engine stops in `drop`.
        unsafe {
            let format = AVAudioFormat::initWithCommonFormat_sampleRate_channels_interleaved(
                AVAudioFormat::alloc(),
                AVAudioCommonFormat::PCMFormatFloat32,
                f64::from(playback_rate),
                1,
                false,
            )
            .context("The speech sample rate is unsupported.")?;
            let sink = AVAudioSinkNode::initWithReceiverBlock(
                AVAudioSinkNode::alloc(),
                RcBlock::as_ptr(&receive),
            );
            let source = AVAudioSourceNode::initWithFormat_renderBlock(
                AVAudioSourceNode::alloc(),
                &format,
                RcBlock::as_ptr(&pull),
            );
            self.engine.attachNode(&sink);
            self.engine.attachNode(&source);
            self.engine.connect_to_format(&self.input, &sink, None);
            let mixer = self.engine.mainMixerNode();
            self.engine
                .connect_to_format(&source, &mixer, Some(&format));
            if self.echo_cancellation {
                // Voice processing needs the speaker's input format to match
                // the microphone's output format.
                self.engine.connect_to_format(
                    &mixer,
                    &self.engine.outputNode(),
                    Some(&self.input_format),
                );
            }
            self.nodes = Some((sink, source));
            self.blocks = Some((receive, pull));
            self.engine.prepare();
            self.engine.startAndReturnError().map_err(|error| {
                anyhow!(
                    "Cannot start the microphone and speaker (CoreAudio error {}). Check microphone permission and the selected devices.",
                    error.code()
                )
            })
        }
    }

    /// False once the engine stops on its own, as it does when a device
    /// changes or disappears.
    pub fn running(&self) -> bool {
        // SAFETY: reads a property of an engine this device owns.
        unsafe { self.engine.isRunning() }
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        // SAFETY: stopping returns only after the render callbacks stop, so
        // the blocks may be released after it.
        unsafe { self.engine.stop() };
    }
}

fn validate_input_format(format: &AVAudioFormat) -> Result<()> {
    // SAFETY: reads immutable format properties from a valid AVAudioFormat.
    unsafe {
        ensure!(
            format.sampleRate() >= 1.0,
            "No microphone is available. Connect one and start voice again."
        );
        ensure!(
            format.commonFormat() == AVAudioCommonFormat::PCMFormatFloat32
                && !format.isInterleaved()
                && format.channelCount() > 0,
            "The microphone's audio format is unsupported."
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_format_requires_non_interleaved_float32() {
        // SAFETY: constructing in-memory AVAudioFormat instances requires no hardware.
        unsafe {
            let ok = AVAudioFormat::initWithCommonFormat_sampleRate_channels_interleaved(
                AVAudioFormat::alloc(),
                AVAudioCommonFormat::PCMFormatFloat32,
                48_000.0,
                1,
                false,
            )
            .expect("valid float32 format");
            assert!(validate_input_format(&ok).is_ok());

            let interleaved = AVAudioFormat::initWithCommonFormat_sampleRate_channels_interleaved(
                AVAudioFormat::alloc(),
                AVAudioCommonFormat::PCMFormatFloat32,
                48_000.0,
                2,
                true,
            )
            .expect("interleaved float32 format");
            assert!(validate_input_format(&interleaved).is_err());

            let int16 = AVAudioFormat::initWithCommonFormat_sampleRate_channels_interleaved(
                AVAudioFormat::alloc(),
                AVAudioCommonFormat::PCMFormatInt16,
                48_000.0,
                1,
                false,
            )
            .expect("int16 format");
            assert!(validate_input_format(&int16).is_err());
        }
    }
}
