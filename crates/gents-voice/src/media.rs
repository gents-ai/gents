use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use gents_protocol::client_media::{
    MediaCall, MediaEvent, MediaHushed, MediaMessage, MediaOpened, MediaOperation, MAX_FRAME_BYTES,
    VERSION,
};
use rapidhash::RapidHashMap;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::VoiceError;

/// Microphone frames and playback reports the media host sends, in order.
pub enum Heard {
    Frame(Vec<i16>),
    Spoken(String),
}

type Pending = Arc<Mutex<RapidHashMap<u32, oneshot::Sender<Result<Value, String>>>>>;

/// A client of `gents-media-host` over its framed JSON protocol.
pub struct Media {
    writer: tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>,
    pending: Pending,
    next: AtomicU32,
    _child: Option<tokio::process::Child>,
}

/// Microphone frames queued between the media host and the conversation,
/// about five seconds; a frame that finds the queue full is dropped, so the
/// reader never stalls the replies the conversation waits on.
const HEARD_FRAMES: usize = 256;

impl Media {
    pub async fn spawn(
        program: &Path,
    ) -> Result<(Self, mpsc::Receiver<Result<Heard, VoiceError>>), VoiceError> {
        let mut child = tokio::process::Command::new(program)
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
    ) -> (Self, mpsc::Receiver<Result<Heard, VoiceError>>) {
        let pending: Pending = Arc::default();
        let (sender, heard) = mpsc::channel(HEARD_FRAMES);
        tokio::spawn(read(reader, pending.clone(), sender));
        (
            Self {
                writer: tokio::sync::Mutex::new(Box::new(writer)),
                pending,
                next: AtomicU32::new(1),
                _child: None,
            },
            heard,
        )
    }

    async fn call<T>(&self, operation: MediaOperation) -> Result<T, VoiceError>
    where
        T: DeserializeOwned,
    {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (reply, answer) = oneshot::channel();
        self.pending
            .lock()
            .expect("pending calls")
            .insert(id, reply);
        let bytes = serde_json::to_vec(&MediaCall { id, operation })
            .map_err(|error| VoiceError::Media(error.to_string()))?;
        {
            let mut writer = self.writer.lock().await;
            writer
                .write_all(&(bytes.len() as u32).to_be_bytes())
                .await?;
            writer.write_all(&bytes).await?;
            writer.flush().await?;
        }
        let value = answer
            .await
            .map_err(|_| VoiceError::Media("The media host stopped.".into()))?
            .map_err(VoiceError::Media)?;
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
    heard: mpsc::Sender<Result<Heard, VoiceError>>,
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
                return Err(VoiceError::Media("The media host sent an invalid frame.".into()));
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).await?;
            let message: MediaMessage =
                serde_json::from_slice(&body).map_err(|error| VoiceError::Media(error.to_string()))?;
            match message {
                MediaMessage::Reply(reply) => {
                    let waiting = pending.lock().expect("pending calls").remove(&reply.id);
                    if let Some(waiting) = waiting {
                        let _ = waiting.send(match reply.error {
                            Some(error) => Err(error),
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
                    match heard.try_send(Ok(Heard::Frame(samples))) {
                        Err(mpsc::error::TrySendError::Closed(_)) => return Ok(()),
                        Err(mpsc::error::TrySendError::Full(_)) => {
                            tracing::warn!("voice: a microphone frame was dropped; the conversation fell behind");
                        }
                        Ok(()) => {}
                    }
                }
                MediaMessage::Event(MediaEvent::Spoken { utterance, .. }) => {
                    if heard.send(Ok(Heard::Spoken(utterance))).await.is_err() {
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
    pending.lock().expect("pending calls").clear();
    if let Err(error) = outcome {
        let _ = heard.send(Err(error)).await;
    }
}
