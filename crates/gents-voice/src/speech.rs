use std::time::Duration;

use futures_util::StreamExt;
use gents_documents::{VoiceSpeech, VoiceTranscription};
use serde::Deserialize;
use tokio::sync::mpsc;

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

#[derive(Clone)]
pub struct Services {
    http: reqwest::Client,
}

impl Default for Services {
    fn default() -> Self {
        let http = reqwest::Client::builder()
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .build()
            .unwrap_or_default();
        Self { http }
    }
}

#[derive(Deserialize)]
struct Transcript {
    text: String,
}

impl Services {
    /// Transcribes 16 kHz mono audio through an OpenAI-style
    /// `/v1/audio/transcriptions` endpoint.
    pub async fn transcribe(
        &self,
        service: &VoiceTranscription,
        language: &str,
        samples: &[i16],
    ) -> Result<String, VoiceError> {
        let file = reqwest::multipart::Part::bytes(wav(samples))
            .file_name("turn.wav")
            .mime_str("audio/wav")
            .map_err(|error| VoiceError::Transcription(error.to_string()))?;
        let mut form = reqwest::multipart::Form::new()
            .part("file", file)
            .text("model", service.model.clone())
            .text("language", language.to_owned())
            .text("response_format", "json");
        if let Some(prompt) = &service.prompt {
            form = form.text("prompt", prompt.clone());
        }
        let response = self
            .http
            .post(&service.url)
            .multipart(form)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| VoiceError::Transcription(error.to_string()))?;
        let transcript: Transcript = response
            .json()
            .await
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
        let response = self
            .http
            .post(&service.url)
            .json(&body)
            .send()
            .await
            .and_then(reqwest::Response::error_for_status)
            .map_err(|error| VoiceError::Speech(error.to_string()))?;
        let mut stream = response.bytes_stream();
        let mut odd: Option<u8> = None;
        let mut piece = Vec::with_capacity(PIECE);
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|error| VoiceError::Speech(error.to_string()))?;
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
