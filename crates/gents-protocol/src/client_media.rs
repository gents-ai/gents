use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const VERSION: u32 = 3;
/// Wire and payload bounds for one media message, limiting transport memory and
/// the amount of audio a host must buffer and process per request.
pub const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
pub const MAX_PCM_BYTES: usize = 3 * 1024 * 1024;
pub const MAX_SECONDS: u32 = 30;
/// Microphone audio leaves the host in frames of this length.
pub const FRAME_MILLIS: u32 = 20;
/// Speech queued and not yet played is bounded to this duration.
pub const MAX_QUEUED_SECONDS: u32 = 60;
/// The error a `speak` call fails with while the queue is full; it succeeds
/// once enough of the queue has played, so a client waits and sends it again.
pub const QUEUE_FULL: &str = "Too much speech is queued. Hush or wait for it to play.";
/// The error a `speak` call fails with while the queue already holds its
/// maximum number of utterances; it succeeds once queued utterances play.
pub const UTTERANCE_QUEUE_FULL: &str =
    "Too many utterances are queued. Hush or wait for them to play.";
pub const MIN_SAMPLE_RATE: u32 = 8_000;
pub const MAX_SAMPLE_RATE: u32 = 48_000;

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(deny_unknown_fields)]
pub struct MediaCall {
    pub id: u32,
    pub operation: MediaOperation,
}

/// One conversation holds the microphone and speaker together: `open` starts
/// both, `speak` queues speech behind what is already queued, `pause` fades
/// playback out and keeps the queue, `resume` plays on from where it paused,
/// `hush` drops every queued sample at once, and `close` releases both devices.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(tag = "command", rename_all = "camelCase")]
#[serde(deny_unknown_fields)]
pub enum MediaOperation {
    Hello {
        version: u32,
    },
    Open {
        token: String,
        #[serde(rename = "captureRate")]
        capture_rate: u32,
        #[serde(rename = "playbackRate")]
        playback_rate: u32,
        #[serde(rename = "echoCancellation")]
        echo_cancellation: bool,
    },
    /// `pcm` is at the conversation's playback rate. `end` marks the last chunk
    /// of `utterance`; a final chunk may be empty.
    Speak {
        utterance: String,
        pcm: String,
        end: bool,
    },
    Pause {},
    Resume {},
    Hush {},
    Close {},
}

/// Transient mono signed 16-bit little-endian PCM. Audio stays outside the
/// durable session and is discarded when its conversation closes.
#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MediaPcmClip {
    pub sample_rate: u32,
    pub pcm: String,
}

impl std::fmt::Debug for MediaPcmClip {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("MediaPcmClip")
            .field("sample_rate", &self.sample_rate)
            .field("encoded_bytes", &self.pcm.len())
            .finish()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum MediaPcmError {
    #[error("Speech audio exceeds the supported format or clip limit.")]
    OutOfBounds,
    #[error("Speech audio is not valid base64 PCM.")]
    InvalidBase64,
    #[error("Speech audio must contain bounded mono signed 16-bit PCM.")]
    InvalidPcm,
}

pub fn supported_sample_rate(rate: u32) -> bool {
    (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate)
}

impl MediaPcmClip {
    fn bytes(&self) -> Result<Vec<u8>, MediaPcmError> {
        use base64::Engine;
        if !(supported_sample_rate(self.sample_rate)
            && self.pcm.len() <= MAX_PCM_BYTES.div_ceil(3) * 4)
        {
            return Err(MediaPcmError::OutOfBounds);
        }
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(&self.pcm)
            .map_err(|_| MediaPcmError::InvalidBase64)?;
        if !(!bytes.is_empty()
            && bytes.len().is_multiple_of(2)
            && bytes.len() <= MAX_PCM_BYTES
            && bytes.len() / 2 <= self.sample_rate as usize * MAX_SECONDS as usize)
        {
            return Err(MediaPcmError::InvalidPcm);
        }
        Ok(bytes)
    }

    pub fn validate(&self) -> Result<(), MediaPcmError> {
        self.bytes().map(drop)
    }

    pub fn samples(&self) -> Result<Vec<i16>, MediaPcmError> {
        let bytes = self.bytes()?;
        let (pairs, _) = bytes.as_chunks::<2>();
        Ok(pairs.iter().map(|pair| i16::from_le_bytes(*pair)).collect())
    }
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(tag = "event", rename_all = "camelCase")]
pub enum MediaEvent {
    /// `FRAME_MILLIS` of microphone audio at the capture rate, base64 PCM.
    Heard { token: String, pcm: String },
    /// The speaker device took the last sample of `utterance`; it is heard
    /// one device buffer later.
    Spoken { token: String, utterance: String },
    /// The conversation ended on a device or transport failure.
    Failed { token: String, message: String },
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MediaOpened {
    /// False where the platform offers no echo cancellation; speech the
    /// speaker plays then reaches the microphone.
    pub echo_cancellation: bool,
    pub frame_millis: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct MediaHushed {
    /// The utterance that was playing, if any, and how much of it was played.
    pub utterance: Option<String>,
    pub played_millis: u32,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
pub struct MediaReply {
    pub id: u32,
    pub result: Value,
    pub error: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[serde(untagged)]
pub enum MediaMessage {
    Reply(MediaReply),
    Event(MediaEvent),
}
