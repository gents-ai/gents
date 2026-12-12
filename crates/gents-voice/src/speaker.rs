use std::sync::Arc;
use std::time::Duration;

use gents_documents::VoiceSpeech;
use nuclei::sync::{mpsc, Mutex};
use nuclei::time::Instant;

use crate::log::VoiceLog;
use crate::media::Media;
use crate::speech::Services;
use crate::VoiceError;

/// Synthesized pieces waiting to be handed to the media host.
const QUEUED_PIECES: usize = 16;
/// Synthesis runs far faster than speech, so a long reply fills the media
/// host's queue; a piece it refuses as too much is offered again this often,
/// as what was queued plays.
const QUEUE_RETRY: Duration = Duration::from_millis(200);

struct Say {
    generation: u64,
    utterance: String,
    text: String,
}

/// What the speaker reports back to the conversation.
pub enum Said {
    /// `samples` of `utterance` have reached the media host so far.
    Progress { utterance: String, samples: u64 },
    /// Synthesis of `utterance` completed cleanly and all `samples` were
    /// handed off and ended on the media host.
    Complete { utterance: String, samples: u64 },
    /// The utterance will not play, or not all of it: synthesis failed or
    /// the media host refused its audio. `playing` is true when partial audio
    /// was handed off and ended on the media host, which will still report it
    /// spoken once that prefix plays out.
    Failed {
        utterance: String,
        error: VoiceError,
        playing: bool,
    },
}

/// How handing a piece to the media host went.
enum Handoff {
    Taken,
    Hushed,
    Refused(VoiceError),
}

/// Speaks sentences one after another. A hush takes the same lock as each
/// handoff to the media host, so nothing queued before a hush plays after it.
pub struct Speaker {
    /// Unbounded: a sentence is text of the reply being said, which the
    /// session already holds whole, and a full queue would stall the
    /// conversation, deaf to the microphone, behind a long reply.
    queue: mpsc::UnboundedSender<Say>,
    handoff: Arc<Mutex<u64>>,
}

impl Speaker {
    pub fn start(
        media: Arc<Media>,
        services: Services,
        speech: VoiceSpeech,
        log: VoiceLog,
    ) -> (Self, mpsc::UnboundedReceiver<Said>) {
        let (queue, mut sentences) = mpsc::unbounded_channel::<Say>();
        let (said, reports) = mpsc::unbounded_channel();
        let handoff = Arc::new(Mutex::new(0u64));
        let generation = handoff.clone();
        nuclei::spawn(async move {
            while let Some(say) = sentences.recv().await {
                if *generation.lock().await != say.generation {
                    continue;
                }
                let asked = Instant::now();
                let (pieces, mut synthesized) = mpsc::channel(QUEUED_PIECES);
                let synthesis = {
                    let services = services.clone();
                    let speech = speech.clone();
                    let text = say.text.clone();
                    nuclei::spawn(async move { services.synthesize(&speech, &text, &pieces).await })
                };
                let mut samples = 0u64;
                let mut outcome = Handoff::Taken;
                while let Some(piece) = synthesized.recv().await {
                    if samples == 0 {
                        log.line(format_args!(
                            "speech {}: first audio synthesized after {}ms",
                            say.utterance,
                            asked.elapsed().as_millis()
                        ));
                    }
                    outcome = hand_off(&media, &generation, &say, &piece, &log).await;
                    if !matches!(outcome, Handoff::Taken) {
                        break;
                    }
                    samples += piece.len() as u64;
                    let _ = said.send(Said::Progress {
                        utterance: say.utterance.clone(),
                        samples,
                    });
                }
                let synthesized = synthesis.cancel().await;
                let refused = match outcome {
                    Handoff::Hushed => continue,
                    Handoff::Refused(error) => Some(error),
                    Handoff::Taken => None,
                };
                let failed = match synthesized {
                    Some(Err(error)) if refused.is_none() => Some(error),
                    _ => refused,
                };
                let current = generation.lock().await;
                if *current != say.generation {
                    continue;
                }
                // An utterance the media host has begun must be ended, even
                // cut short, or every one after it is refused.
                let mut playing = false;
                if samples > 0 {
                    if let Err(error) = media.speak(&say.utterance, &[], true).await {
                        log.line(format_args!(
                            "speech {}: ending it failed: {error}",
                            say.utterance
                        ));
                        let _ = said.send(Said::Failed {
                            utterance: say.utterance.clone(),
                            error,
                            playing: false,
                        });
                        continue;
                    }
                    playing = true;
                }
                drop(current);
                let failed = failed
                    .or_else(|| (samples == 0).then(|| VoiceError::Speech("no audio".into())));
                if let Some(error) = failed {
                    log.line(format_args!(
                        "speech {}: failed after {samples} samples: {error}",
                        say.utterance
                    ));
                    let _ = said.send(Said::Failed {
                        utterance: say.utterance.clone(),
                        error,
                        playing,
                    });
                } else {
                    let _ = said.send(Said::Complete {
                        utterance: say.utterance.clone(),
                        samples,
                    });
                }
            }
        })
        .detach();
        (Self { queue, handoff }, reports)
    }

    pub async fn say(&self, utterance: String, text: String) -> Result<(), VoiceError> {
        let generation = *self.handoff.lock().await;
        self.queue
            .send(Say {
                generation,
                utterance,
                text,
            })
            .map_err(|_| VoiceError::Speech("The speaker stopped.".into()))
    }

    /// Drops every queued sentence and stops playback.
    pub async fn hush(
        &self,
        media: &Media,
    ) -> Result<gents_protocol::client_media::MediaHushed, VoiceError> {
        let mut generation = self.handoff.lock().await;
        *generation += 1;
        media.hush().await
    }
}

/// Hands `piece` to the media host, waiting while its queue is full; the lock
/// is let go between tries, so a hush is never held up.
async fn hand_off(
    media: &Media,
    generation: &Mutex<u64>,
    say: &Say,
    piece: &[i16],
    log: &VoiceLog,
) -> Handoff {
    let mut waited: Option<Instant> = None;
    loop {
        let current = generation.lock().await;
        if *current != say.generation {
            return Handoff::Hushed;
        }
        match media.speak(&say.utterance, piece, false).await {
            Ok(()) => {
                if let Some(since) = waited {
                    log.line(format_args!(
                        "speech {}: queue had room again after {}ms",
                        say.utterance,
                        since.elapsed().as_millis()
                    ));
                }
                return Handoff::Taken;
            }
            Err(VoiceError::QueueFull(_)) => {
                drop(current);
                if waited.is_none() {
                    log.line(format_args!(
                        "speech {}: media queue full, waiting for it to play",
                        say.utterance
                    ));
                    waited = Some(Instant::now());
                }
                nuclei::time::sleep(QUEUE_RETRY).await;
            }
            Err(error) => {
                log.line(format_args!(
                    "speech {}: media host refused audio: {error}",
                    say.utterance
                ));
                return Handoff::Refused(error);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use gents_protocol::client_media::QUEUE_FULL;
    use nuclei::io::{AsyncReadExt, AsyncWriteExt};
    use nuclei::net::TcpListener;
    use nuclei::sync::watch;
    use serde_json::{json, Value};

    use super::*;

    /// A speech service answering every request with `bytes` of PCM.
    async fn speech_service(bytes: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        nuclei::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                nuclei::spawn(async move {
                    let mut buffer = Vec::new();
                    loop {
                        let head_end = loop {
                            if let Some(end) =
                                buffer.windows(4).position(|window| window == b"\r\n\r\n")
                            {
                                break end + 4;
                            }
                            let mut chunk = [0; 4096];
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            }
                        };
                        let head = String::from_utf8_lossy(&buffer[..head_end]).to_lowercase();
                        let length = head
                            .lines()
                            .find_map(|line| line.strip_prefix("content-length:"))
                            .map_or(0, |value| value.trim().parse::<usize>().unwrap());
                        while buffer.len() < head_end + length {
                            let mut chunk = [0; 4096];
                            match socket.read(&mut chunk).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                            }
                        }
                        buffer.drain(..head_end + length);
                        let reply = format!("HTTP/1.1 200 OK\r\ncontent-length: {bytes}\r\n\r\n");
                        if socket.write_all(reply.as_bytes()).await.is_err()
                            || socket.write_all(&vec![1; bytes]).await.is_err()
                        {
                            return;
                        }
                    }
                })
                .detach();
            }
        })
        .detach();
        format!("http://{address}/v1/audio/speech")
    }

    /// The speak calls a fake media host received: utterance, samples, end.
    type Calls = Arc<std::sync::Mutex<Vec<(String, usize, bool)>>>;

    /// A fake media host: what it took, and a tick per call it took, so a
    /// test waits on the host rather than polling a clock.
    struct Host {
        calls: Calls,
        taken: watch::Receiver<u64>,
    }

    impl Host {
        /// Waits until `ready` holds, on the host taking a call.
        async fn waits_for(&self, mut ready: impl FnMut() -> bool) {
            let mut taken = self.taken.clone();
            while !ready() {
                taken
                    .changed()
                    .await
                    .expect("the media host stopped taking calls");
            }
        }

        fn calls(&self) -> Vec<(String, usize, bool)> {
            self.calls.lock().unwrap().clone()
        }
    }

    /// A media host that refuses the first `full` audio pieces as a full
    /// queue and, if `broken`, every piece of utterance `broken` with
    /// another error; it records the speak calls it takes.
    fn media_host(full: usize, broken: Option<&'static str>) -> (Arc<Media>, Host) {
        let (engine_side, host_side) = nuclei::io::duplex(1 << 20);
        let (engine_read, engine_write) = nuclei::io::split(engine_side);
        let (mut host_read, mut host_write) = nuclei::io::split(host_side);
        let calls: Calls = Arc::default();
        let taken = calls.clone();
        let (ticked, ticks) = watch::channel(0u64);
        let refusals = Arc::new(AtomicUsize::new(full));
        nuclei::spawn(async move {
            loop {
                let mut header = [0; 4];
                if host_read.read_exact(&mut header).await.is_err() {
                    return;
                }
                let mut body = vec![0; u32::from_be_bytes(header) as usize];
                host_read.read_exact(&mut body).await.unwrap();
                let call: Value = serde_json::from_slice(&body).unwrap();
                let operation = &call["operation"];
                let mut error = Value::Null;
                if operation["command"] == "speak" {
                    let utterance = operation["utterance"].as_str().unwrap().to_owned();
                    let pcm = operation["pcm"].as_str().unwrap();
                    let samples = pcm.len() / 4 * 3 / 2;
                    let end = operation["end"].as_bool().unwrap();
                    if samples > 0 && broken == Some(utterance.as_str()) {
                        error = json!("The device went away.");
                    } else if samples > 0 && refuse(&refusals) {
                        error = json!(QUEUE_FULL);
                    } else {
                        let tick = {
                            let mut taken = taken.lock().unwrap();
                            taken.push((utterance, samples, end));
                            taken.len() as u64
                        };
                        let _ = ticked.send(tick);
                    }
                }
                let reply = json!({ "id": call["id"], "result": null, "error": error })
                    .to_string()
                    .into_bytes();
                if host_write
                    .write_all(&(reply.len() as u32).to_be_bytes())
                    .await
                    .is_err()
                    || host_write.write_all(&reply).await.is_err()
                {
                    return;
                }
            }
        })
        .detach();
        let (media, _heard) = Media::connect(engine_read, engine_write);
        (
            Arc::new(media),
            Host {
                calls,
                taken: ticks,
            },
        )
    }

    /// Takes one refusal if any are left.
    fn refuse(left: &AtomicUsize) -> bool {
        let mut now = left.load(Ordering::SeqCst);
        while now > 0 {
            match left.compare_exchange(now, now - 1, Ordering::SeqCst, Ordering::SeqCst) {
                Ok(_) => return true,
                Err(actual) => now = actual,
            }
        }
        false
    }

    fn speech(url: String) -> VoiceSpeech {
        VoiceSpeech {
            url,
            model: "tts".into(),
            voice: None,
            sample_rate: 24_000,
        }
    }

    #[nuclei::test]
    async fn a_full_queue_is_waited_out_and_nothing_is_lost() {
        let url = speech_service(9_600).await;
        let (media, calls) = media_host(3, None);
        let (speaker, mut said) = Speaker::start(
            media,
            crate::test_support::services(),
            speech(url),
            VoiceLog::off(),
        );
        speaker
            .say("u1".into(), "First sentence.".into())
            .await
            .unwrap();
        speaker
            .say("u2".into(), "Second sentence.".into())
            .await
            .unwrap();
        calls
            .waits_for(|| {
                calls
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .filter(|(_, _, end)| *end)
                    .count()
                    >= 2
            })
            .await;
        let calls = calls.calls();
        let audio = |utterance: &str| -> usize {
            calls
                .iter()
                .filter(|(said, _, _)| said == utterance)
                .map(|(_, samples, _)| samples)
                .sum()
        };
        assert_eq!(audio("u1"), 4_800);
        assert_eq!(audio("u2"), 4_800);
        assert_eq!(calls.last().unwrap(), &("u2".to_owned(), 0, true));
        while let Ok(report) = said.try_recv() {
            assert!(
                !matches!(report, Said::Failed { .. }),
                "a full queue is not a failure"
            );
        }
    }

    /// A long story streamed faster than it could be said: the conversation
    /// must keep handing over sentences, and stay free to hear the
    /// microphone, however far behind the speaker falls.
    #[nuclei::test]
    async fn saying_never_waits_for_the_speaker_to_catch_up() {
        let url = speech_service(9_600).await;
        let (media, _calls) = media_host(usize::MAX, None);
        let (speaker, _said) = Speaker::start(
            media,
            crate::test_support::services(),
            speech(url),
            VoiceLog::off(),
        );
        nuclei::time::timeout(Duration::from_secs(5), async {
            for sentence in 0..200 {
                speaker
                    .say(format!("u{sentence}"), "A sentence of the story.".into())
                    .await
                    .unwrap();
            }
        })
        .await
        .expect("saying waited on a speaker that had fallen behind");
    }

    #[nuclei::test]
    async fn refused_audio_is_reported_and_the_next_sentence_still_plays() {
        let url = speech_service(9_600).await;
        let (media, calls) = media_host(0, Some("u1"));
        let (speaker, mut said) = Speaker::start(
            media,
            crate::test_support::services(),
            speech(url),
            VoiceLog::off(),
        );
        speaker
            .say("u1".into(), "First sentence.".into())
            .await
            .unwrap();
        speaker
            .say("u2".into(), "Second sentence.".into())
            .await
            .unwrap();
        let failed = nuclei::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(Said::Failed { utterance, .. }) = said.recv().await {
                    break utterance;
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(failed, "u1");
        calls
            .waits_for(|| {
                calls
                    .calls
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|(said, _, end)| said == "u2" && *end)
            })
            .await;
    }
}
