use std::future::Future;
use std::time::Duration;

use edge::Edge;
use gents_documents::{VoiceSpeech, VoiceTranscription};
use nuclei::sync::mpsc;
use serde::Deserialize;

use crate::listen::RATE;
use crate::VoiceError;

/// Speech is handed to the media host in pieces of at most this many
/// samples, so playback starts before synthesis ends.
const PIECE: usize = 4_800;
/// A local model server that cannot be reached at once is not running.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// A request that goes this long without a byte has stalled: a reply would
/// otherwise wait on it forever. Loading a model takes a few seconds at most.
const READ_TIMEOUT: Duration = Duration::from_secs(30);
/// Separates the parts of a transcription request. None of them can hold
/// it: the audio is a WAV header and samples, and the fields are a model
/// name, a language code and a prompt, none of which spell this out.
const BOUNDARY: &str = "gents-voice-7f3c1a9e5d2b4c6a8e0f";

#[derive(Clone)]
pub struct Services {
    http: net::http::Client,
}

#[derive(Deserialize)]
struct Transcript {
    text: String,
}

impl Services {
    /// Speech services reached over `edge`, the caller's network runtime.
    pub fn new(edge: Edge) -> Result<Self, VoiceError> {
        let http = net::http::Client::builder(edge)
            .connect_timeout(CONNECT_TIMEOUT)
            .build()
            .map_err(|error| VoiceError::Speech(error.to_string()))?;
        Ok(Self { http })
    }

    /// Transcribes 16 kHz mono audio through an OpenAI-style
    /// `/v1/audio/transcriptions` endpoint.
    pub async fn transcribe(
        &self,
        service: &VoiceTranscription,
        language: &str,
        samples: &[i16],
    ) -> Result<String, VoiceError> {
        let mut fields = vec![
            ("model", service.model.as_str()),
            ("language", language),
            ("response_format", "json"),
        ];
        if let Some(prompt) = &service.prompt {
            fields.push(("prompt", prompt));
        }
        let failed = |error: net::Error| VoiceError::Transcription(error.to_string());
        let response = stalls(
            self.http
                .post(service.url.as_str())
                .header(
                    "content-type",
                    format!("multipart/form-data; boundary={BOUNDARY}"),
                )
                .body(form(&fields, &wav(samples)))
                .send(),
        )
        .await
        .ok_or_else(|| VoiceError::Transcription("the transcription service stalled".into()))?
        .and_then(net::http::Response::error_for_status)
        .map_err(failed)?;
        let body = stalls(response.bytes())
            .await
            .ok_or_else(|| VoiceError::Transcription("the transcription service stalled".into()))?
            .map_err(failed)?;
        let transcript: Transcript = serde_json::from_slice(&body)
            .map_err(|error| VoiceError::Transcription(error.to_string()))?;
        Ok(transcript.text.trim().to_owned())
    }

    /// Synthesizes `text` through an OpenAI-style `/v1/audio/speech` endpoint
    /// and sends its PCM in pieces as it arrives.
    pub async fn synthesize(
        &self,
        service: &VoiceSpeech,
        text: &str,
        pieces: &mpsc::Sender<Vec<i16>>,
    ) -> Result<(), VoiceError> {
        let mut body = serde_json::json!({
            "model": service.model,
            "input": text,
            "response_format": "pcm",
        });
        if let Some(voice) = &service.voice {
            body["voice"] = voice.clone().into();
        }
        let stalled = || VoiceError::Speech("the speech service stalled".into());
        let mut response = stalls(self.http.post(service.url.as_str()).json(&body).send())
            .await
            .ok_or_else(stalled)?
            .and_then(net::http::Response::error_for_status)
            .map_err(|error| VoiceError::Speech(error.to_string()))?;
        let mut odd: Option<u8> = None;
        let mut piece = Vec::with_capacity(PIECE);
        while let Some(chunk) = stalls(response.chunk())
            .await
            .ok_or_else(stalled)?
            .map_err(|error| VoiceError::Speech(error.to_string()))?
        {
            let mut bytes = chunk.as_ref();
            if chunk.is_empty() {
                continue;
            }
            if let Some(low) = odd.take() {
                piece.push(i16::from_le_bytes([low, bytes[0]]));
                bytes = &bytes[1..];
            }
            let (pairs, rest) = bytes.as_chunks::<2>();
            for pair in pairs {
                piece.push(i16::from_le_bytes(*pair));
                if piece.len() >= PIECE
                    && pieces
                        .send(std::mem::replace(&mut piece, Vec::with_capacity(PIECE)))
                        .await
                        .is_err()
                {
                    return Ok(());
                }
            }
            odd = rest.first().copied();
        }
        if !piece.is_empty() {
            let _ = pieces.send(piece).await;
        }
        Ok(())
    }
}

/// `step`'s output, or `None` once it went `READ_TIMEOUT` without one.
async fn stalls<T>(step: impl Future<Output = T>) -> Option<T> {
    nuclei::time::timeout(READ_TIMEOUT, step).await.ok()
}

/// A `multipart/form-data` body: the text `fields`, then `audio` as the file
/// `turn.wav`.
fn form(fields: &[(&str, &str)], audio: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(audio.len() + 512);
    for (name, value) in fields {
        body.extend_from_slice(
            format!("--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n").as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"turn.wav\"\r\nContent-Type: audio/wav\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(audio);
    body.extend_from_slice(format!("\r\n--{BOUNDARY}--\r\n").as_bytes());
    body
}

fn wav(samples: &[i16]) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut out = Vec::with_capacity(44 + data as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&RATE.to_le_bytes());
    out.extend_from_slice(&(RATE * 2).to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}
