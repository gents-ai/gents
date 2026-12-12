use std::collections::VecDeque;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use gents_protocol::client_media::{
    MediaCall, MediaEvent, MediaHushed, MediaMessage, MediaOpened, MediaOperation, MAX_FRAME_BYTES,
    QUEUE_FULL, UTTERANCE_QUEUE_FULL, VERSION,
};
use nuclei::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use nuclei::sync::{mpsc, oneshot};
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::VoiceError;

/// Microphone frames and playback reports the media host sends, in order.
pub enum Heard {
    Frame(Vec<i16>),
    Spoken(String),
}

/// What the media host sent, in order. The reader never waits for the
/// conversation to take any of it: a call's reply queues behind whatever came
/// before it, so a reader that waited on a busy conversation would hold back
/// the reply that conversation, or its speaker, waits on.
pub struct HeardQueue {
    messages: mpsc::UnboundedReceiver<Result<Heard, VoiceError>>,
    buffered: VecDeque<Result<Heard, VoiceError>>,
    frames: Arc<AtomicUsize>,
}

impl HeardQueue {
    /// The next message, or `None` once the reader has stopped. Cancel-safe.
    pub async fn recv(&mut self) -> Option<Result<Heard, VoiceError>> {
        let message = match self.buffered.pop_front() {
            Some(message) => Some(message),
            None => self.messages.recv().await,
        };
        if let Some(Ok(Heard::Frame(_))) = message {
            self.frames.fetch_sub(1, Ordering::Relaxed);
        }
        message
    }

    /// Takes every `Heard::Spoken` already queued by the reader, preserving
    /// microphone frames and errors in order for later `recv` calls.
    pub fn drain_spoken(&mut self) -> Vec<String> {
        let mut spoken = Vec::new();
        while let Ok(message) = self.messages.try_recv() {
            match message {
                Ok(Heard::Spoken(utterance)) => spoken.push(utterance),
                other => self.buffered.push_back(other),
            }
        }
        spoken
    }
}

#[derive(Default)]
struct PendingCalls {
    calls: RapidHashMap<u32, oneshot::Sender<Result<Value, VoiceError>>>,
    closed: bool,
}

type Pending = Arc<Mutex<PendingCalls>>;

/// A client of `gents-media-host` over its framed JSON protocol.
pub struct Media {
    writer: nuclei::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: Pending,
    next: AtomicU32,
    _child: Option<nuclei::process::Child>,
}

/// Microphone frames queued between the media host and the conversation,
/// about five seconds; a frame that finds this many unread is dropped.
/// Playback reports are never dropped: there is one per utterance said.
const HEARD_FRAMES: usize = 256;

impl Media {
    pub async fn spawn(program: &Path) -> Result<(Self, HeardQueue), VoiceError> {
        let mut child = nuclei::process::Command::new(program)
            .arg("--stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|error| VoiceError::Media(format!("{}: {error}", program.display())))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let (media, heard) = Self::connect(stdout, stdin);
        let media = Self {
            _child: Some(child),
            ..media
        };
        media.hello().await?;
        Ok((media, heard))
    }

    pub fn connect(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
    ) -> (Self, HeardQueue) {
        let pending: Pending = Arc::default();
        let (sender, messages) = mpsc::unbounded_channel();
        let frames = Arc::new(AtomicUsize::new(0));
        nuclei::spawn(read(reader, pending.clone(), sender, frames.clone())).detach();
        (
            Self {
                writer: nuclei::sync::Mutex::new(Box::new(writer)),
                pending,
                next: AtomicU32::new(1),
                _child: None,
            },
            HeardQueue {
                messages,
                buffered: VecDeque::new(),
                frames,
            },
        )
    }

    async fn call<T>(&self, operation: MediaOperation) -> Result<T, VoiceError>
    where
        T: DeserializeOwned,
    {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        {
            let mut pending = self.pending.lock().expect("pending calls");
            if pending.closed {
                return Err(VoiceError::Media("The media host stopped.".into()));
            }
            pending.calls.insert(id, reply);
        }
        let bytes = match serde_json::to_vec(&MediaCall { id, operation }) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.pending
                    .lock()
                    .expect("pending calls")
                    .calls
                    .remove(&id);
                return Err(VoiceError::Media(error.to_string()));
            }
        };
        let write_result = {
            let mut writer = self.writer.lock().await;
            async {
                writer
                    .write_all(&(bytes.len() as u32).to_be_bytes())
                    .await?;
                writer.write_all(&bytes).await?;
                writer.flush().await
            }
            .await
        };
        if let Err(error) = write_result {
            self.pending
                .lock()
                .expect("pending calls")
                .calls
                .remove(&id);
            return Err(error.into());
        }
        let value = answer
            .await
            .map_err(|_| VoiceError::Media("The media host stopped.".into()))??;
        serde_json::from_value(value).map_err(|error| VoiceError::Media(error.to_string()))
    }

    async fn hello(&self) -> Result<(), VoiceError> {
        self.call::<Value>(MediaOperation::Hello { version: VERSION })
            .await
            .map(drop)
    }

    pub async fn open(
        &self,
        capture_rate: u32,
        playback_rate: u32,
    ) -> Result<MediaOpened, VoiceError> {
        self.call(MediaOperation::Open {
            token: "voice".into(),
            capture_rate,
            playback_rate,
            echo_cancellation: true,
        })
        .await
    }

    pub async fn speak(
        &self,
        utterance: &str,
        samples: &[i16],
        end: bool,
    ) -> Result<(), VoiceError> {
        let bytes: Vec<u8> = samples
            .iter()
            .flat_map(|sample| sample.to_le_bytes())
            .collect();
        self.call::<Value>(MediaOperation::Speak {
            utterance: utterance.to_owned(),
            pcm: base64::engine::general_purpose::STANDARD.encode(bytes),
            end,
        })
        .await
        .map(drop)
    }

    pub async fn pause(&self) -> Result<(), VoiceError> {
        self.call::<Value>(MediaOperation::Pause {}).await.map(drop)
    }

    pub async fn resume(&self) -> Result<(), VoiceError> {
        self.call::<Value>(MediaOperation::Resume {})
            .await
            .map(drop)
    }

    pub async fn hush(&self) -> Result<MediaHushed, VoiceError> {
        self.call(MediaOperation::Hush {}).await
    }

    pub async fn close(&self) -> Result<(), VoiceError> {
        self.call::<Value>(MediaOperation::Close {}).await.map(drop)
    }
}

async fn read(
    mut reader: impl AsyncRead + Unpin,
    pending: Pending,
    heard: mpsc::UnboundedSender<Result<Heard, VoiceError>>,
    frames: Arc<AtomicUsize>,
) {
    let outcome = async {
        loop {
            let mut header = [0; 4];
            if let Err(error) = reader.read_exact(&mut header).await {
                return if error.kind() == std::io::ErrorKind::UnexpectedEof {
                    Err(VoiceError::Media("The media host stopped.".into()))
                } else {
                    Err(error.into())
                };
            }
            let length = u32::from_be_bytes(header) as usize;
            if !(1..=MAX_FRAME_BYTES).contains(&length) {
                return Err(VoiceError::Media(
                    "The media host sent an invalid frame.".into(),
                ));
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await?;
            let message: MediaMessage = serde_json::from_slice(&body)
                .map_err(|error| VoiceError::Media(error.to_string()))?;
            match message {
                MediaMessage::Reply(reply) => {
                    let waiting = pending
                        .lock()
                        .expect("pending calls")
                        .calls
                        .remove(&reply.id);
                    if let Some(waiting) = waiting {
                        let _ = waiting.send(match reply.error {
                            Some(error) if speaks_queue_full(&error) => {
                                Err(VoiceError::QueueFull(error))
                            }
                            Some(error) => Err(VoiceError::Media(error)),
                            None => Ok(reply.result),
                        });
                    }
                }
                MediaMessage::Event(MediaEvent::Heard { pcm, .. }) => {
                    let bytes = base64::engine::general_purpose::STANDARD
                        .decode(pcm)
                        .map_err(|error| VoiceError::Media(error.to_string()))?;
                    let samples = bytes
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|pair| i16::from_le_bytes(*pair))
                        .collect();
                    if frames.load(Ordering::Relaxed) >= HEARD_FRAMES {
                        tracing::warn!(
                            "voice: a microphone frame was dropped; the conversation fell behind"
                        );
                        continue;
                    }
                    frames.fetch_add(1, Ordering::Relaxed);
                    if heard.send(Ok(Heard::Frame(samples))).is_err() {
                        return Ok(());
                    }
                }
                MediaMessage::Event(MediaEvent::Spoken { utterance, .. }) => {
                    if heard.send(Ok(Heard::Spoken(utterance))).is_err() {
                        return Ok(());
                    }
                }
                MediaMessage::Event(MediaEvent::Failed { message, .. }) => {
                    return Err(VoiceError::Media(message));
                }
            }
        }
    }
    .await;
    {
        let mut pending = pending.lock().expect("pending calls");
        pending.closed = true;
        pending.calls.clear();
    }
    if let Err(error) = outcome {
        let _ = heard.send(Err(error));
    }
}

/// Whether the media host refused a call because its speech queue was full
/// (by audio duration or utterance count), which a `speak` succeeds once
/// enough of the queue has played.
///
/// External premise: the media host names a full queue only in the reply's
/// error text, the `QUEUE_FULL` and `UTTERANCE_QUEUE_FULL` wordings
/// `gents_protocol::client_media` fixes.
fn speaks_queue_full(error: &str) -> bool {
    error.contains(QUEUE_FULL) || error.contains(UTTERANCE_QUEUE_FULL)
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use std::time::Duration;

    use super::*;

    async fn send(host: &mut (impl AsyncWrite + Unpin), message: Value) {
        let bytes = message.to_string().into_bytes();
        host.write_all(&(bytes.len() as u32).to_be_bytes())
            .await
            .unwrap();
        host.write_all(&bytes).await.unwrap();
    }

    /// The hang from the live test: a long reply kept the conversation from
    /// reading what the media host sent, frames filled the queue, and a
    /// playback report then held the reader, and with it the reply the
    /// speaker was waiting on.
    #[nuclei::test]
    async fn a_reply_reaches_its_caller_while_the_conversation_reads_nothing() {
        let (engine_side, host_side) = nuclei::io::duplex(1 << 22);
        let (engine_read, engine_write) = nuclei::io::split(engine_side);
        let (mut host_read, mut host_write) = nuclei::io::split(host_side);
        let (media, mut heard) = Media::connect(engine_read, engine_write);
        nuclei::spawn(async move {
            let mut header = [0; 4];
            host_read.read_exact(&mut header).await.unwrap();
            let mut body = vec![0; u32::from_be_bytes(header) as usize];
            host_read.read_exact(&mut body).await.unwrap();
            let call: Value = serde_json::from_slice(&body).unwrap();
            let pcm = base64::engine::general_purpose::STANDARD.encode([0u8; 640]);
            for _ in 0..HEARD_FRAMES + 10 {
                send(
                    &mut host_write,
                    json!({ "event": "heard", "token": "voice", "pcm": pcm }),
                )
                .await;
            }
            send(
                &mut host_write,
                json!({ "event": "spoken", "token": "voice", "utterance": "u1" }),
            )
            .await;
            send(
                &mut host_write,
                json!({ "id": call["id"], "result": null, "error": null }),
            )
            .await;
            std::future::pending::<()>().await;
        })
        .detach();
        nuclei::time::timeout(Duration::from_secs(5), media.pause())
            .await
            .expect("the reply was held behind messages the conversation had not read")
            .unwrap();
        let mut frames = 0;
        loop {
            match heard.recv().await {
                Some(Ok(Heard::Frame(_))) => frames += 1,
                Some(Ok(Heard::Spoken(utterance))) => {
                    assert_eq!(utterance, "u1");
                    break;
                }
                _ => panic!("the playback report was lost"),
            }
        }
        assert_eq!(
            frames, HEARD_FRAMES,
            "frames past the cap are dropped, the report is not"
        );
    }

    #[nuclei::test]
    async fn hush_fails_immediately_after_media_host_emits_failed() {
        let (engine_side, host_side) = nuclei::io::duplex(1 << 16);
        let (engine_read, engine_write) = nuclei::io::split(engine_side);
        let (_host_read, mut host_write) = nuclei::io::split(host_side);
        let (media, mut heard) = Media::connect(engine_read, engine_write);
        // Keep the host side open (as a live host process does after emitting Failed)
        // so writes still succeed even though the reader task has exited.
        nuclei::spawn(async move {
            send(
                &mut host_write,
                json!({ "event": "failed", "token": "voice", "message": "audio device lost" }),
            )
            .await;
            std::future::pending::<()>().await;
        })
        .detach();
        let err = nuclei::time::timeout(Duration::from_secs(5), heard.recv())
            .await
            .expect("failed event never arrived")
            .expect("heard queue closed without error")
            .err()
            .expect("expected Failed error");
        assert!(matches!(err, VoiceError::Media(ref m) if m.contains("audio device lost")));

        let hushed = nuclei::time::timeout(Duration::from_secs(5), media.hush())
            .await
            .expect("hush hung after media reader exited on Failed");
        assert!(matches!(hushed, Err(VoiceError::Media(_))));
        let closed = nuclei::time::timeout(Duration::from_secs(5), media.close())
            .await
            .expect("close hung after media reader exited on Failed");
        assert!(matches!(closed, Err(VoiceError::Media(_))));
    }

    #[nuclei::test]
    async fn utterance_count_limit_maps_to_queue_full() {
        let (engine_side, host_side) = nuclei::io::duplex(1 << 16);
        let (engine_read, engine_write) = nuclei::io::split(engine_side);
        let (mut host_read, mut host_write) = nuclei::io::split(host_side);
        let (media, _heard) = Media::connect(engine_read, engine_write);
        nuclei::spawn(async move {
            let mut header = [0; 4];
            host_read.read_exact(&mut header).await.unwrap();
            let mut body = vec![0; u32::from_be_bytes(header) as usize];
            host_read.read_exact(&mut body).await.unwrap();
            let call: Value = serde_json::from_slice(&body).unwrap();
            send(
                &mut host_write,
                json!({ "id": call["id"], "result": null, "error": UTTERANCE_QUEUE_FULL }),
            )
            .await;
            std::future::pending::<()>().await;
        })
        .detach();
        let err = nuclei::time::timeout(Duration::from_secs(5), media.speak("u257", &[1, 2], true))
            .await
            .expect("speak timed out")
            .expect_err("utterance limit must fail");
        assert!(
            matches!(err, VoiceError::QueueFull(ref msg) if msg == UTTERANCE_QUEUE_FULL),
            "expected QueueFull, got {err:?}"
        );
    }
}
