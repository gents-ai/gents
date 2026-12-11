#[cfg(target_os = "macos")]
mod apple;
mod mic;
mod permission;
#[cfg(not(target_os = "macos"))]
mod portable;
mod speaker;
mod wire;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anyhow::{anyhow, ensure, Context, Result};
use base64::Engine;
use serde_json::{json, Value};

use gents_protocol::client_media::{
    supported_sample_rate, MediaCall as Call, MediaEvent, MediaMessage, MediaOpened,
    MediaOperation as Operation, MediaPcmClip, MediaReply, FRAME_MILLIS, MAX_PCM_BYTES,
    MAX_SECONDS, VERSION,
};

#[cfg(target_os = "macos")]
use apple::Device;
#[cfg(not(target_os = "macos"))]
use portable::Device;

/// Outgoing messages waiting for stdout: a few seconds of microphone frames.
const OUTGOING_MESSAGES: usize = 256;
/// A stopped device is left this long to settle into its new mode.
const RESTART_DELAY: Duration = Duration::from_millis(250);
/// Restarts in a row before a device that keeps stopping has failed.
const MAX_RESTARTS: u32 = 5;
/// A device that runs this long after a restart has settled.
const STEADY_RUN: Duration = Duration::from_secs(5);

fn main() -> Result<()> {
    let arguments = std::env::args().skip(1).collect::<Vec<_>>();
    if arguments == ["--describe"] {
        serde_json::to_writer(
            std::io::stdout().lock(),
            &json!({
                "name": env!("CARGO_PKG_NAME"), "version": env!("CARGO_PKG_VERSION"),
                "protocolVersion": VERSION, "os": std::env::consts::OS, "arch": std::env::consts::ARCH,
                "maxFrameBytes": wire::MAX_FRAME_BYTES, "maxPcmBytes": MAX_PCM_BYTES,
                "maxSeconds": MAX_SECONDS, "frameMillis": FRAME_MILLIS,
            }),
        )?;
        return Ok(());
    }
    ensure!(
        arguments == ["--stdio"],
        "Use --stdio to attach a client, or --describe to inspect this artifact."
    );
    serve()
}

/// The audio owner never waits on stdout. A bounded writer queue isolates
/// stalled pipes; EOF, writer failure and backpressure drop every stream.
fn serve() -> Result<()> {
    let stopped = Arc::new(AtomicBool::new(false));
    let (incoming, calls) = mpsc::sync_channel::<Result<Call>>(8);
    let closed = stopped.clone();
    std::thread::spawn(move || {
        let mut input = std::io::stdin().lock();
        loop {
            match wire::read(&mut input) {
                Ok(Some(value)) => {
                    let call = serde_json::from_value(value).map_err(|_| anyhow::anyhow!("Invalid media command. Install matching Gents and media host versions."));
                    if incoming.send(call).is_err() {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    let _ = incoming.try_send(Err(error));
                    break;
                }
            }
        }
        closed.store(true, Ordering::Release);
    });
    let (outgoing, messages) = mpsc::sync_channel::<MediaMessage>(OUTGOING_MESSAGES);
    let closed = stopped.clone();
    let writer = std::thread::spawn(move || {
        let mut output = std::io::stdout().lock();
        for message in messages {
            if wire::write(&mut output, &message).is_err() {
                break;
            }
        }
        closed.store(true, Ordering::Release);
    });
    let emit = |message| {
        outgoing
            .try_send(message)
            .context("Media output is unavailable or stalled.")
    };
    let mut initialized = false;
    let mut conversation: Option<Conversation> = None;
    while !stopped.load(Ordering::Acquire) {
        let mut pending_capture: Option<mic::Framer> = None;
        if let Some(active) = conversation.as_mut() {
            active.report_spoken(&emit)?;
            if let Some(message) = active.tend(Instant::now()) {
                let token = active.token.clone();
                conversation = None;
                emit(MediaMessage::Event(MediaEvent::Failed { token, message }))?;
            }
        }
        let call = match calls.recv_timeout(Duration::from_millis(10)) {
            Ok(call) => call?,
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        };
        let result = (|| -> Result<Value> {
            if let Operation::Hello { version } = call.operation {
                ensure!(
                    !initialized && version == VERSION,
                    "Incompatible media protocol. Install matching Gents and media host versions."
                );
                initialized = true;
                return Ok(json!({"version": VERSION, "frameMillis": FRAME_MILLIS}));
            }
            ensure!(
                initialized,
                "Initialize the media protocol before using a device."
            );
            match call.operation {
                Operation::Hello { .. } => {
                    anyhow::bail!("The media protocol is already initialized.")
                }
                Operation::Open {
                    token,
                    capture_rate,
                    playback_rate,
                    echo_cancellation,
                } => {
                    valid_token(&token)?;
                    ensure!(
                        conversation.is_none(),
                        "Close the active conversation first."
                    );
                    ensure!(
                        supported_sample_rate(capture_rate)
                            && supported_sample_rate(playback_rate)
                            && capture_rate.is_multiple_of(1000 / FRAME_MILLIS),
                        "Choose capture and playback rates from 8 to 48 kHz, the capture rate a multiple of 50 Hz."
                    );
                    let (active, framer) = Conversation::open(
                        token,
                        capture_rate,
                        playback_rate,
                        echo_cancellation,
                        &stopped,
                        outgoing.clone(),
                    )?;
                    let opened = MediaOpened {
                        echo_cancellation: active.echo_cancellation(),
                        frame_millis: FRAME_MILLIS,
                    };
                    conversation = Some(active);
                    pending_capture = Some(framer);
                    Ok(serde_json::to_value(opened)?)
                }
                Operation::Speak {
                    utterance,
                    pcm,
                    end,
                } => {
                    valid_token(&utterance)?;
                    let active = conversation
                        .as_mut()
                        .context("Open a conversation first.")?;
                    let samples: Vec<f32> = if pcm.is_empty() && end {
                        Vec::new()
                    } else {
                        MediaPcmClip {
                            sample_rate: active.speaker.rate(),
                            pcm,
                        }
                        .samples()?
                        .into_iter()
                        .map(|sample| f32::from(sample) / 32_768.0)
                        .collect()
                    };
                    active.speaker.speak(utterance, &samples, end)?;
                    Ok(Value::Null)
                }
                Operation::Pause {} => {
                    conversation
                        .as_mut()
                        .context("Open a conversation first.")?
                        .speaker
                        .pause();
                    Ok(Value::Null)
                }
                Operation::Resume {} => {
                    conversation
                        .as_mut()
                        .context("Open a conversation first.")?
                        .speaker
                        .resume();
                    Ok(Value::Null)
                }
                Operation::Hush {} => {
                    let active = conversation
                        .as_mut()
                        .context("Open a conversation first.")?;
                    let (spoken, hushed) = active.speaker.hush();
                    for utterance in spoken {
                        emit(MediaMessage::Event(MediaEvent::Spoken {
                            token: active.token.clone(),
                            utterance,
                        }))?;
                    }
                    Ok(serde_json::to_value(hushed)?)
                }
                Operation::Close {} => {
                    conversation = None;
                    Ok(Value::Null)
                }
            }
        })();
        emit(MediaMessage::Reply(match result {
            Ok(value) => MediaReply {
                id: call.id,
                result: value,
                error: None,
            },
            Err(error) => MediaReply {
                id: call.id,
                result: Value::Null,
                error: Some(error.to_string()),
            },
        }))?;
        // A conversation's first frame follows the reply that opened it.
        if let (Some(framer), Some(active)) = (pending_capture.take(), conversation.as_mut()) {
            active.start_capture(framer);
        }
    }
    drop(conversation);
    drop(outgoing);
    let _ = writer.join();
    for call in calls.try_iter() {
        call?;
    }
    Ok(())
}

/// One open microphone and speaker. Dropping it stops the device before the
/// queues and the capture thread, so no callback outlives the queues it feeds.
/// A device that stops on its own, as one does when it changes mode, starts
/// again on the current default devices with the same speech queue.
struct Conversation {
    device: Option<Device>,
    capture: Option<Capture>,
    speaker: speaker::Speaker,
    render: Arc<Mutex<speaker::Render>>,
    restarts: Restarts,
    restart_error: Option<String>,
    token: String,
    capture_rate: u32,
    playback_rate: u32,
    echo_cancellation: bool,
    outgoing: mpsc::SyncSender<MediaMessage>,
}

impl Conversation {
    fn open(
        token: String,
        capture_rate: u32,
        playback_rate: u32,
        echo_cancellation: bool,
        stopped: &AtomicBool,
        outgoing: mpsc::SyncSender<MediaMessage>,
    ) -> Result<(Self, mic::Framer)> {
        permission::authorize(stopped)?;
        let (speaker, render) = speaker::queue(playback_rate);
        let mut conversation = Self {
            device: None,
            capture: None,
            speaker,
            render: Arc::new(Mutex::new(render)),
            restarts: Restarts::default(),
            restart_error: None,
            token,
            capture_rate,
            playback_rate,
            echo_cancellation,
            outgoing,
        };
        let framer = conversation.start()?;
        Ok((conversation, framer))
    }

    /// Starts the device; its microphone frames wait in the returned framer
    /// until `start_capture` sends them on.
    fn start(&mut self) -> Result<mic::Framer> {
        let mut device = Device::open(self.echo_cancellation)?;
        let (feed, framer) = mic::queue(device.input_rate(), self.capture_rate)?;
        device.start(feed, self.render.clone(), self.playback_rate)?;
        self.device = Some(device);
        Ok(framer)
    }

    fn start_capture(&mut self, framer: mic::Framer) {
        self.capture = Some(Capture::spawn(
            self.token.clone(),
            framer,
            self.outgoing.clone(),
        ));
    }

    fn echo_cancellation(&self) -> bool {
        self.device.as_ref().is_some_and(Device::echo_cancellation)
    }

    fn report_spoken(&mut self, emit: &impl Fn(MediaMessage) -> Result<()>) -> Result<()> {
        for utterance in self.speaker.spoken() {
            emit(MediaMessage::Event(MediaEvent::Spoken {
                token: self.token.clone(),
                utterance,
            }))?;
        }
        Ok(())
    }

    /// Starts a stopped device again; returns why the conversation cannot go on.
    fn tend(&mut self, now: Instant) -> Option<String> {
        if let Some(message) = self.capture.as_ref().and_then(Capture::failure) {
            return Some(message);
        }
        if self.device.as_ref().is_some_and(Device::running) {
            self.restarts.running(now);
            return None;
        }
        match self.restarts.stopped(now) {
            Restart::Wait => None,
            Restart::Now => {
                self.device = None;
                self.capture = None;
                self.restart_error = match self.start() {
                    Ok(framer) => {
                        self.start_capture(framer);
                        None
                    }
                    Err(error) => Some(error.to_string()),
                };
                None
            }
            Restart::GiveUp => Some(self.restart_error.take().unwrap_or_else(|| {
                "The microphone or speaker stopped or changed. Start voice again.".to_owned()
            })),
        }
    }
}

enum Restart {
    Wait,
    Now,
    GiveUp,
}

/// When to start a device that stopped on its own. Bluetooth headsets stop the
/// device each time they switch mode, sometimes several times in a second, so
/// only a device that keeps stopping without a steady run between has failed.
#[derive(Default)]
struct Restarts {
    attempts: u32,
    stopped: Option<Instant>,
    started: Option<Instant>,
}

impl Restarts {
    fn running(&mut self, now: Instant) {
        self.stopped = None;
        if self
            .started
            .is_some_and(|started| now.duration_since(started) >= STEADY_RUN)
        {
            self.attempts = 0;
        }
    }

    fn stopped(&mut self, now: Instant) -> Restart {
        if self.attempts >= MAX_RESTARTS {
            return Restart::GiveUp;
        }
        let stopped = *self.stopped.get_or_insert(now);
        if now.duration_since(stopped) < RESTART_DELAY {
            return Restart::Wait;
        }
        self.attempts += 1;
        self.stopped = None;
        self.started = Some(now);
        Restart::Now
    }
}

/// Frames microphone audio off the device thread and sends it to the client.
struct Capture {
    stop: Arc<AtomicBool>,
    failure: Arc<Mutex<Option<String>>>,
    thread: Option<JoinHandle<()>>,
}

impl Capture {
    fn failure(&self) -> Option<String> {
        self.failure.lock().ok().and_then(|value| value.clone())
    }

    fn spawn(
        token: String,
        mut framer: mic::Framer,
        outgoing: mpsc::SyncSender<MediaMessage>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let failure = Arc::new(Mutex::new(None));
        let thread = {
            let stop = stop.clone();
            let failure = failure.clone();
            std::thread::spawn(move || {
                while !stop.load(Ordering::Acquire) {
                    let result = framer.frames(|frame| {
                        let bytes: Vec<u8> = frame
                            .iter()
                            .flat_map(|sample| sample.to_le_bytes())
                            .collect();
                        outgoing
                            .try_send(MediaMessage::Event(MediaEvent::Heard {
                                token: token.clone(),
                                pcm: base64::engine::general_purpose::STANDARD.encode(bytes),
                            }))
                            .map_err(|_| anyhow!("Media output is unavailable or stalled."))
                    });
                    if let Err(error) = result {
                        if let Ok(mut slot) = failure.lock() {
                            *slot = Some(error.to_string());
                        }
                        break;
                    }
                    std::thread::park_timeout(Duration::from_millis(5));
                }
            })
        };
        Self {
            stop,
            failure,
            thread: Some(thread),
        }
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

fn valid_token(token: &str) -> Result<()> {
    ensure!(
        !token.is_empty()
            && token.len() <= 128
            && token
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-'),
        "Invalid media operation identity."
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn playback_rejects_malformed_oversized_and_unaligned_audio() {
        for value in ["", "!", "AA=="] {
            assert!(gents_protocol::client_media::MediaPcmClip {
                pcm: value.into(),
                sample_rate: 48_000
            }
            .samples()
            .is_err());
        }
        assert!(gents_protocol::client_media::MediaPcmClip {
            pcm: "A".repeat(MAX_PCM_BYTES.div_ceil(3) * 4 + 1),
            sample_rate: 48_000
        }
        .samples()
        .is_err());
        assert_eq!(
            gents_protocol::client_media::MediaPcmClip {
                pcm: "AID/fw==".into(),
                sample_rate: 48_000
            }
            .samples()
            .unwrap(),
            [i16::MIN, i16::MAX]
        );
    }

    #[test]
    fn a_device_that_stops_starts_again_once_it_settles() {
        let start = Instant::now();
        let mut restarts = Restarts::default();
        assert!(matches!(restarts.stopped(start), Restart::Wait));
        assert!(matches!(
            restarts.stopped(start + RESTART_DELAY / 2),
            Restart::Wait
        ));
        assert!(matches!(
            restarts.stopped(start + RESTART_DELAY),
            Restart::Now
        ));
    }

    #[test]
    fn a_device_that_keeps_stopping_fails_unless_it_runs_steadily_between() {
        let mut now = Instant::now();
        let mut restarts = Restarts::default();
        let stop = |restarts: &mut Restarts, now: &mut Instant| {
            assert!(matches!(restarts.stopped(*now), Restart::Wait));
            *now += RESTART_DELAY;
            restarts.stopped(*now)
        };
        for _ in 0..MAX_RESTARTS {
            assert!(matches!(stop(&mut restarts, &mut now), Restart::Now));
            now += STEADY_RUN / 2;
            restarts.running(now);
        }
        assert!(matches!(restarts.stopped(now), Restart::GiveUp));

        let mut restarts = Restarts::default();
        for _ in 0..MAX_RESTARTS * 2 {
            assert!(matches!(stop(&mut restarts, &mut now), Restart::Now));
            now += STEADY_RUN;
            restarts.running(now);
        }
    }

    #[test]
    fn commands_reject_unknown_fields() {
        assert!(serde_json::from_value::<Call>(
            json!({"id":1,"operation":{"command":"speak","utterance":"a","pcm":"","end":true}})
        )
        .is_ok());
        assert!(serde_json::from_value::<Call>(
            json!({"id":1,"operation":{"command":"hush","pcm":"secret"}})
        )
        .is_err());
        assert!(serde_json::from_value::<Call>(
            json!({"id":1,"operation":{"command":"close"},"extra":true})
        )
        .is_err());
    }
}
