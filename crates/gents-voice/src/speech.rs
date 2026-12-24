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
/// Uploading a full 60 s turn (~1.9 MB WAV) and waiting for the speech or
/// transcription service's compute and response headers.
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);
/// Once response headers arrive, a body read that goes this long without a
/// byte has stalled: a reply would otherwise wait on it forever.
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
        let mut response = within(
            RESPONSE_TIMEOUT,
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
        .ok_or_else(|| VoiceError::Transcription("the transcription service timed out".into()))?
        .and_then(net::http::Response::error_for_status)
        .map_err(failed)?;
        let mut body = Vec::new();
        while let Some(chunk) = within(READ_TIMEOUT, response.chunk())
            .await
            .ok_or_else(|| VoiceError::Transcription("the transcription service stalled".into()))?
            .map_err(failed)?
        {
            body.extend_from_slice(&chunk);
        }
        let transcript: Transcript = serde_json::from_slice(&body)
            .map_err(|error| VoiceError::Transcription(error.to_string()))?;
        Ok(transcript.text.trim().to_owned())
    }

    /// Synthesizes `text` through an OpenAI-style `/v1/audio/speech` endpoint
    /// and sends its PCM in pieces as it arrives. The profile's `options` go
    /// into the same request body; validation keeps them off the fields set
    /// here.
    pub async fn synthesize(
        &self,
        service: &VoiceSpeech,
        text: &str,
        pieces: &mpsc::Sender<Vec<i16>>,
    ) -> Result<(), VoiceError> {
        let mut body: serde_json::Map<String, serde_json::Value> = service
            .options
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        body.insert("model".into(), service.model.clone().into());
        body.insert("input".into(), text.into());
        body.insert("response_format".into(), "pcm".into());
        if let Some(voice) = &service.voice {
            body.insert("voice".into(), voice.clone().into());
        }
        let timed_out = || VoiceError::Speech("the speech service timed out".into());
        let stalled = || VoiceError::Speech("the speech service stalled".into());
        let mut response = within(
            RESPONSE_TIMEOUT,
            self.http.post(service.url.as_str()).json(&body).send(),
        )
        .await
        .ok_or_else(timed_out)?
        .and_then(net::http::Response::error_for_status)
        .map_err(|error| VoiceError::Speech(error.to_string()))?;
        let mut odd: Option<u8> = None;
        let mut piece = Vec::with_capacity(PIECE);
        while let Some(chunk) = within(READ_TIMEOUT, response.chunk())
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

/// `step`'s output, or `None` once `limit` elapses without one.
async fn within<T>(limit: Duration, step: impl Future<Output = T>) -> Option<T> {
    nuclei::time::timeout(limit, step).await.ok()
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

#[cfg(test)]
mod tests {
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};
    use nuclei::net::TcpListener;
    use nuclei::sync::oneshot;
    use nuclei::time::Instant;

    use super::*;

    async fn read_request(socket: &mut nuclei::net::TcpStream) -> Vec<u8> {
        let mut buffer = Vec::new();
        let head_end = loop {
            if let Some(end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                break end + 4;
            }
            let mut chunk = [0; 4096];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            buffer.extend_from_slice(&chunk[..read]);
        };
        let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
        let length = head
            .lines()
            .find_map(|line| line.strip_prefix("content-length:"))
            .map_or(0, |value| value.trim().parse::<usize>().unwrap());
        while buffer.len() < head_end + length {
            let mut chunk = [0; 65536];
            let read = socket.read(&mut chunk).await.unwrap();
            assert!(read > 0);
            buffer.extend_from_slice(&chunk[..read]);
        }
        buffer[head_end..head_end + length].to_vec()
    }

    #[test]
    fn slow_transcription_compute_is_not_treated_as_a_read_stall() {
        edge::testing::paused(|edge| async move {
            // Keep real clock running while loopback TCP connects and uploads so
            // paused-clock auto-advance never fires CONNECT_TIMEOUT mid-handshake.
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (received_tx, received_rx) = oneshot::channel();
            let (release_tx, release_rx) = oneshot::channel();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                let _ = received_tx.send(());
                let _ = release_rx.await;
                let body = br#"{"text":"Transcribed after slow compute."}"#;
                let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                let _ = socket.write_all(reply.as_bytes()).await;
                let _ = socket.write_all(body).await;
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceTranscription {
                url: format!("http://{address}/v1/audio/transcriptions"),
                model: "stt".into(),
                prompt: None,
            };
            let task =
                nuclei::spawn(async move { services.transcribe(&endpoint, "en", &[0; 320]).await });
            received_rx.await.unwrap();

            nuclei::time::pause();
            nuclei::time::advance(READ_TIMEOUT + Duration::from_secs(15)).await;
            nuclei::time::resume();
            let _ = release_tx.send(());

            let transcript = task.await.unwrap();
            assert_eq!(transcript, "Transcribed after slow compute.");
        });
    }

    #[test]
    fn transcription_headers_beyond_compute_budget_time_out() {
        edge::testing::paused(|edge| async move {
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (received_tx, received_rx) = oneshot::channel();
            let (_hold_tx, hold_rx) = oneshot::channel::<()>();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                let _ = received_tx.send(());
                let _ = hold_rx.await;
                drop(socket);
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceTranscription {
                url: format!("http://{address}/v1/audio/transcriptions"),
                model: "stt".into(),
                prompt: None,
            };
            let started = Instant::now();
            let task =
                nuclei::spawn(async move { services.transcribe(&endpoint, "en", &[0; 320]).await });
            received_rx.await.unwrap();

            nuclei::time::pause();
            let error = task.await.unwrap_err();
            assert!(
                matches!(error, VoiceError::Transcription(ref message) if message.contains("timed out")),
                "{error:?}"
            );
            assert!(
                started.elapsed() >= RESPONSE_TIMEOUT,
                "{:?}",
                started.elapsed()
            );
        });
    }

    #[test]
    fn stalled_speech_stream_fails_at_read_timeout() {
        edge::testing::paused(|edge| async move {
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let first_piece = vec![0u8; PIECE * 2];
            let total_bytes = first_piece.len() + 64;
            let (_hold_tx, hold_rx) = oneshot::channel::<()>();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                let header = format!("HTTP/1.1 200 OK\r\ncontent-length: {total_bytes}\r\n\r\n");
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&first_piece).await;
                let _ = socket.flush().await;
                let _ = hold_rx.await;
                drop(socket);
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceSpeech {
                url: format!("http://{address}/v1/audio/speech"),
                model: "tts".into(),
                voice: None,
                sample_rate: 24_000,
                options: Default::default(),
            };
            let (tx, mut rx) = mpsc::channel(4);
            let started = Instant::now();
            let task =
                nuclei::spawn(async move { services.synthesize(&endpoint, "Hello.", &tx).await });
            let piece = rx.recv().await.unwrap();
            assert_eq!(piece.len(), PIECE);

            nuclei::time::pause();
            let error = task.await.unwrap_err();
            let elapsed = started.elapsed();
            assert!(
                matches!(error, VoiceError::Speech(ref message) if message.contains("stalled")),
                "{error:?}"
            );
            assert!(
                elapsed >= READ_TIMEOUT && elapsed < RESPONSE_TIMEOUT,
                "{elapsed:?}"
            );
        });
    }

    #[test]
    fn speech_options_reach_the_request_beside_the_fields_gents_sets() {
        edge::testing::paused(|edge| async move {
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (body_tx, body_rx) = oneshot::channel();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                let body = read_request(&mut socket).await;
                let pcm = [0u8; PIECE * 2];
                let header = format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", pcm.len());
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(&pcm).await;
                let _ = body_tx.send(body);
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceSpeech {
                url: format!("http://{address}/v1/audio/speech"),
                model: "qwen3-tts".into(),
                voice: Some("ryan".into()),
                sample_rate: 24_000,
                options: serde_json::from_value(serde_json::json!({
                    "stream": true,
                    "streaming_interval": 0.32,
                    "instruct": "Warm and relaxed.",
                }))
                .unwrap(),
            };
            let (tx, mut rx) = mpsc::channel(4);
            services.synthesize(&endpoint, "Hello.", &tx).await.unwrap();
            assert_eq!(rx.recv().await.unwrap().len(), PIECE);

            let sent: serde_json::Value = serde_json::from_slice(&body_rx.await.unwrap()).unwrap();
            assert_eq!(
                sent,
                serde_json::json!({
                    "model": "qwen3-tts",
                    "input": "Hello.",
                    "voice": "ryan",
                    "response_format": "pcm",
                    "stream": true,
                    "streaming_interval": 0.32,
                    "instruct": "Warm and relaxed.",
                })
            );
        });
    }

    #[test]
    fn progressing_transcription_body_past_read_timeout_succeeds() {
        edge::testing::paused(|edge| async move {
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (part1_tx, part1_rx) = oneshot::channel();
            let (send2_tx, send2_rx) = oneshot::channel();
            let (part2_tx, part2_rx) = oneshot::channel();
            let (send3_tx, send3_rx) = oneshot::channel();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                let parts: [&[u8]; 3] = [br#"{"text":"Streamed "#, b"across ", br#"chunks."}"#];
                let total: usize = parts.iter().map(|part| part.len()).sum();
                let header = format!("HTTP/1.1 200 OK\r\ncontent-length: {total}\r\n\r\n");
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(parts[0]).await;
                let _ = socket.flush().await;
                let _ = part1_tx.send(());
                let _ = send2_rx.await;
                let _ = socket.write_all(parts[1]).await;
                let _ = socket.flush().await;
                let _ = part2_tx.send(());
                let _ = send3_rx.await;
                let _ = socket.write_all(parts[2]).await;
                let _ = socket.flush().await;
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceTranscription {
                url: format!("http://{address}/v1/audio/transcriptions"),
                model: "stt".into(),
                prompt: None,
            };
            let task =
                nuclei::spawn(async move { services.transcribe(&endpoint, "en", &[0; 320]).await });

            part1_rx.await.unwrap();
            nuclei::time::pause();
            nuclei::time::advance(Duration::from_secs(20)).await;
            nuclei::time::resume();
            let _ = send2_tx.send(());

            part2_rx.await.unwrap();
            nuclei::time::pause();
            nuclei::time::advance(Duration::from_secs(20)).await;
            nuclei::time::resume();
            let _ = send3_tx.send(());

            let transcript = task.await.unwrap();
            assert_eq!(transcript, "Streamed across chunks.");
        });
    }

    #[test]
    fn stalled_transcription_body_fails_at_read_timeout() {
        edge::testing::paused(|edge| async move {
            nuclei::time::resume();
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let (part1_tx, part1_rx) = oneshot::channel();
            let (_hold_tx, hold_rx) = oneshot::channel::<()>();
            nuclei::spawn(async move {
                let (mut socket, _) = listener.accept().await.unwrap();
                read_request(&mut socket).await;
                let header = "HTTP/1.1 200 OK\r\ncontent-length: 64\r\n\r\n";
                let _ = socket.write_all(header.as_bytes()).await;
                let _ = socket.write_all(br#"{"text":"half"#).await;
                let _ = socket.flush().await;
                let _ = part1_tx.send(());
                let _ = hold_rx.await;
                drop(socket);
            })
            .detach();

            let services = Services::new(edge).unwrap();
            let endpoint = VoiceTranscription {
                url: format!("http://{address}/v1/audio/transcriptions"),
                model: "stt".into(),
                prompt: None,
            };
            let started = Instant::now();
            let task =
                nuclei::spawn(async move { services.transcribe(&endpoint, "en", &[0; 320]).await });
            part1_rx.await.unwrap();

            nuclei::time::pause();
            let error = task.await.unwrap_err();
            let elapsed = started.elapsed();
            assert!(
                matches!(error, VoiceError::Transcription(ref message) if message.contains("stalled")),
                "{error:?}"
            );
            assert!(
                elapsed >= READ_TIMEOUT && elapsed < RESPONSE_TIMEOUT,
                "{elapsed:?}"
            );
        });
    }
}
