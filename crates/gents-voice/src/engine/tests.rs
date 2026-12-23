use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use base64::Engine as _;
use gents_documents::{VoiceProfile, VoiceSpeech, VoiceTranscription, VoiceTurn};
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::net::TcpListener;
use nuclei::sync::{oneshot, watch};
use serde_json::{json, Value};

use edge::Edge;

use super::converse;
use crate::decide::Phase;
use crate::log::VoiceLog;
use crate::media::{HeardQueue, Media};
use crate::speech::Services;
use crate::spoken::generic_script;
use crate::test_support::Recorder;
use crate::{Turn, TurnEvent};

/// Speech services on the test's isolated runtime.
fn services(edge: &Edge) -> Services {
    Services::new(edge.clone()).unwrap()
}

/// Runs `body` on an isolated runtime with the real clock active so loopback
/// HTTP never races a paused-clock auto-advance, while `advance_virtual` can
/// still step `Instant::now()` monotonically when a test exercises a timer.
fn run_engine_test<F, Fut>(body: F)
where
    F: FnOnce(Edge) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    edge::testing::paused(|edge| async move {
        nuclei::time::resume();
        body(edge).await;
    });
}

/// Moves `Instant::now()` forward monotonically without running real wall time.
async fn advance_virtual(by: Duration) {
    nuclei::time::pause();
    nuclei::time::advance(by).await;
    nuclei::time::resume();
}

/// A speech service whose transcriptions all read `text`; it counts them.
async fn speech_service(text: &'static str) -> (String, Arc<AtomicUsize>) {
    speech_service_over(text, 0).await
}

/// A speech service that reads `text` from audio longer than `min_bytes` and
/// nothing from shorter audio; it counts its transcriptions.
async fn speech_service_over(text: &'static str, min_bytes: usize) -> (String, Arc<AtomicUsize>) {
    speech_service_reading(Arc::new(
        move |length| if length > min_bytes { text } else { "" },
    ))
    .await
}

/// What a test speech service reads from a request body this many bytes long.
type Reading = Arc<dyn Fn(usize) -> &'static str + Send + Sync>;

/// How a test speech service answers a `/v1/audio/speech` synthesis request.
enum SpeechMode {
    /// Complete synthesis of 9600 bytes (4800 samples) of PCM.
    Complete,
    /// Sends the first 9600 bytes (4800 samples) and then holds the stream open
    /// until `hold` resolves, keeping synthesis streaming (incomplete).
    PartialHold {
        reply_calls: Arc<AtomicUsize>,
        hold: Arc<Mutex<Option<oneshot::Receiver<()>>>>,
    },
    /// Declares 30000 bytes of PCM, sends 9600 bytes, and then closes the
    /// socket so synthesis fails mid-stream after partial audio.
    FailAfterPartial { reply_calls: Arc<AtomicUsize> },
    /// Fails every non-warmup synthesis request with HTTP 500 before sending audio.
    FailAll { reply_calls: Arc<AtomicUsize> },
}

/// A speech service whose transcriptions read what `read` makes of their
/// length; it counts them.
async fn speech_service_reading(read: Reading) -> (String, Arc<AtomicUsize>) {
    speech_service_with(read, Arc::new(SpeechMode::Complete)).await
}

async fn speech_service_with(read: Reading, mode: Arc<SpeechMode>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let transcriptions = Arc::new(AtomicUsize::new(0));
    let counted = transcriptions.clone();
    nuclei::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let counted = counted.clone();
            let read = read.clone();
            let mode = mode.clone();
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
                        let mut chunk = [0; 65536];
                        match socket.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
                        }
                    }
                    let req_body = buffer[head_end..head_end + length].to_vec();
                    buffer.drain(..head_end + length);
                    if head.contains("/transcriptions") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let body = json!({ "text": read(length) }).to_string().into_bytes();
                        let reply =
                            format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                        if socket.write_all(reply.as_bytes()).await.is_err()
                            || socket.write_all(&body).await.is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    // Warm-up always asks for "Okay." and gets a normal complete clip.
                    let is_warmup = serde_json::from_slice::<Value>(&req_body)
                        .ok()
                        .and_then(|v| v["input"].as_str().map(|s| s == "Okay."))
                        .unwrap_or(false);
                    if is_warmup {
                        let body = vec![0x40u8; 9600];
                        let reply =
                            format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                        if socket.write_all(reply.as_bytes()).await.is_err()
                            || socket.write_all(&body).await.is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    match mode.as_ref() {
                        SpeechMode::Complete => {
                            let body = vec![0x40u8; 9600];
                            let reply = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n",
                                body.len()
                            );
                            if socket.write_all(reply.as_bytes()).await.is_err()
                                || socket.write_all(&body).await.is_err()
                            {
                                return;
                            }
                        }
                        SpeechMode::PartialHold { reply_calls, hold } => {
                            let n = reply_calls.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                let reply = "HTTP/1.1 200 OK\r\ncontent-length: 96000\r\n\r\n";
                                if socket.write_all(reply.as_bytes()).await.is_err()
                                    || socket.write_all(&vec![0x40u8; 9600]).await.is_err()
                                    || socket.flush().await.is_err()
                                {
                                    return;
                                }
                                let rx = hold.lock().unwrap().take();
                                if let Some(rx) = rx {
                                    let _ = rx.await;
                                }
                                return;
                            }
                            let body = vec![0x40u8; 9600];
                            let reply = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n",
                                body.len()
                            );
                            if socket.write_all(reply.as_bytes()).await.is_err()
                                || socket.write_all(&body).await.is_err()
                            {
                                return;
                            }
                        }
                        SpeechMode::FailAfterPartial { reply_calls } => {
                            let n = reply_calls.fetch_add(1, Ordering::SeqCst);
                            if n == 0 {
                                let reply = "HTTP/1.1 200 OK\r\ncontent-length: 30000\r\n\r\n";
                                let _ = socket.write_all(reply.as_bytes()).await;
                                let _ = socket.write_all(&vec![0x40u8; 9600]).await;
                                let _ = socket.flush().await;
                                return;
                            }
                            let body = vec![0x40u8; 9600];
                            let reply = format!(
                                "HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n",
                                body.len()
                            );
                            if socket.write_all(reply.as_bytes()).await.is_err()
                                || socket.write_all(&body).await.is_err()
                            {
                                return;
                            }
                        }
                        SpeechMode::FailAll { reply_calls } => {
                            reply_calls.fetch_add(1, Ordering::SeqCst);
                            let reply =
                                "HTTP/1.1 500 Internal Server Error\r\ncontent-length: 0\r\n\r\n";
                            if socket.write_all(reply.as_bytes()).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            })
            .detach();
        }
    })
    .detach();
    (format!("http://{address}/v1/audio"), transcriptions)
}

fn profile(base: &str) -> VoiceProfile {
    VoiceProfile {
        voice_profile_id: "test".into(),
        node_did: "did:key:node".into(),
        display_name: None,
        description: None,
        agent_did: None,
        language: "en".into(),
        transcription: VoiceTranscription {
            url: format!("{base}/transcriptions"),
            model: "stt".into(),
            prompt: None,
        },
        speech: VoiceSpeech {
            url: format!("{base}/speech"),
            model: "tts".into(),
            voice: None,
            sample_rate: 24_000,
            options: Default::default(),
        },
        turn: VoiceTurn::default(),
        dictionary_ids: vec!["test".into()],
        created_at: None,
        tags: Vec::new(),
    }
}

/// A vowel at 130 Hz with three formants, which the detector scores as speech.
fn vowel(samples: usize) -> Vec<i16> {
    let rate = 16_000.0;
    (0..samples)
        .map(|index| {
            let time = index as f32 / rate;
            let pitch = 130.0 * (1.0 + 0.05 * (2.0 * std::f32::consts::PI * 4.0 * time).sin());
            let mut sample = 0.0;
            for harmonic in 1..40 {
                let frequency = pitch * harmonic as f32;
                let gain: f32 = [(700.0, 120.0), (1200.0, 150.0), (2600.0, 200.0)]
                    .iter()
                    .map(|(centre, width): &(f32, f32)| {
                        1.0 / (1.0 + ((frequency - centre) / width).powi(2))
                    })
                    .sum();
                sample +=
                    gain / harmonic as f32 * (2.0 * std::f32::consts::PI * frequency * time).sin();
            }
            (sample * 6000.0).clamp(-32_000.0, 32_000.0) as i16
        })
        .collect()
}

/// Half a second of silence, then `speech`.
fn after_silence(speech: &[i16]) -> Vec<i16> {
    let mut audio = vec![0; 8_000];
    audio.extend_from_slice(speech);
    audio
}

#[derive(Default)]
struct HushReply {
    spoken_before: Vec<String>,
    utterance: Option<String>,
    played_millis: u32,
}

struct Host {
    writer: Arc<nuclei::sync::Mutex<nuclei::io::WriteHalf<nuclei::io::DuplexStream>>>,
    frames_sent: AtomicU64,
    hushes: Arc<AtomicUsize>,
    /// How many pauses it has taken.
    pauses: watch::Receiver<usize>,
    resumes: watch::Receiver<usize>,
    /// Every `(utterance, sample_count, end)` `speak` call received.
    speaks: watch::Receiver<Vec<(String, usize, bool)>>,
    hush_reply: Arc<Mutex<HushReply>>,
}

impl Host {
    /// Feeds `samples` as 20 ms (320-sample) `heard` frames.
    async fn hear(&self, samples: &[i16]) {
        for chunk in samples.chunks(320) {
            let mut frame = [0i16; 320];
            frame[..chunk.len()].copy_from_slice(chunk);
            let bytes: Vec<u8> = frame
                .iter()
                .flat_map(|sample| sample.to_le_bytes())
                .collect();
            let pcm = base64::engine::general_purpose::STANDARD.encode(bytes);
            self.frames_sent.fetch_add(1, Ordering::SeqCst);
            assert!(
                send(
                    &self.writer,
                    json!({ "event": "heard", "token": "voice", "pcm": pcm }),
                )
                .await
            );
        }
    }

    /// Waits until `Conversation::hear` has processed every frame sent by this host so far.
    async fn drain_frames(&self, frames: &mut watch::Receiver<u64>) {
        let expected = self.frames_sent.load(Ordering::SeqCst);
        let waited = nuclei::time::timeout(
            Duration::from_secs(30),
            frames.wait_for(|&count| count >= expected),
        )
        .await;
        assert!(
            matches!(waited, Ok(Ok(_))),
            "engine never processed all {expected} frames; got {}",
            *frames.borrow()
        );
    }

    /// Feeds `millis` of silence in 20 ms frames.
    async fn silence(&self, millis: u32) {
        let frames = millis.div_ceil(20) as usize;
        let silence = vec![0i16; frames * 320];
        self.hear(&silence).await;
    }

    /// Emits a `Spoken` playback completion event for `utterance`.
    async fn emit_spoken(&self, utterance: &str) {
        assert!(
            send(
                &self.writer,
                json!({ "event": "spoken", "token": "voice", "utterance": utterance }),
            )
            .await
        );
    }

    /// Configures what the next `hush` call emits before replying and returns.
    fn on_hush(&self, spoken_before: Vec<String>, utterance: Option<&str>, played_millis: u32) {
        *self.hush_reply.lock().unwrap() = HushReply {
            spoken_before,
            utterance: utterance.map(str::to_owned),
            played_millis,
        };
    }

    /// Waits until a `speak` call matching `utterance` and `end` arrives.
    async fn waits_for_speak(&mut self, utterance: &str, end: bool) {
        let waited = nuclei::time::timeout(
            Duration::from_secs(30),
            self.speaks.wait_for(|calls| {
                calls
                    .iter()
                    .any(|(id, _, is_end)| id == utterance && *is_end == end)
            }),
        )
        .await;
        assert!(
            matches!(waited, Ok(Ok(_))),
            "host never received speak({utterance:?}, end={end}); saw {:?}",
            *self.speaks.borrow()
        );
    }
}

/// A frame-driven fake media host: tests feed audio frames explicitly on demand
/// rather than racing a background timer against loopback HTTP.
fn media_host() -> (Media, HeardQueue, Host) {
    let (engine_side, host_side) = nuclei::io::duplex(1 << 20);
    let (engine_read, engine_write) = nuclei::io::split(engine_side);
    let (mut host_read, host_write) = nuclei::io::split(host_side);
    let host_write = Arc::new(nuclei::sync::Mutex::new(host_write));
    let writer = host_write.clone();
    let hushes = Arc::new(AtomicUsize::new(0));
    let hushed = hushes.clone();
    let (paused, pauses) = watch::channel(0);
    let (resumed, resumes) = watch::channel(0);
    let (spoke, speaks) = watch::channel(Vec::new());
    let hush_reply = Arc::new(Mutex::new(HushReply::default()));
    let hush_config = hush_reply.clone();
    nuclei::spawn(async move {
        loop {
            let mut header = [0; 4];
            if host_read.read_exact(&mut header).await.is_err() {
                return;
            }
            let mut body = vec![0; u32::from_be_bytes(header) as usize];
            host_read.read_exact(&mut body).await.unwrap();
            let call: Value = serde_json::from_slice(&body).unwrap();
            let result = match call["operation"]["command"].as_str().unwrap() {
                "open" => json!({ "echoCancellation": true, "frameMillis": 20 }),
                "speak" => {
                    let utterance = call["operation"]["utterance"].as_str().unwrap().to_owned();
                    let pcm = call["operation"]["pcm"].as_str().unwrap();
                    let samples = base64::engine::general_purpose::STANDARD
                        .decode(pcm)
                        .unwrap()
                        .len()
                        / 2;
                    let end = call["operation"]["end"].as_bool().unwrap();
                    spoke.send_modify(|calls| calls.push((utterance.clone(), samples, end)));
                    json!(null)
                }
                "hush" => {
                    hushed.fetch_add(1, Ordering::SeqCst);
                    let reply = {
                        let mut guard = hush_config.lock().unwrap();
                        std::mem::take(&mut *guard)
                    };
                    for utterance in reply.spoken_before {
                        send(
                            &host_write,
                            json!({ "event": "spoken", "token": "voice", "utterance": utterance }),
                        )
                        .await;
                    }
                    json!({ "utterance": reply.utterance, "playedMillis": reply.played_millis })
                }
                "pause" => {
                    paused.send_modify(|taken| *taken += 1);
                    json!(null)
                }
                "resume" => {
                    resumed.send_modify(|taken| *taken += 1);
                    json!(null)
                }
                _ => json!({}),
            };
            send(
                &host_write,
                json!({ "id": call["id"], "result": result, "error": null }),
            )
            .await;
        }
    })
    .detach();
    let (media, heard) = Media::connect(engine_read, engine_write);
    (
        media,
        heard,
        Host {
            writer,
            frames_sent: AtomicU64::new(0),
            hushes,
            pauses,
            resumes,
            speaks,
            hush_reply,
        },
    )
}

async fn send(
    writer: &nuclei::sync::Mutex<nuclei::io::WriteHalf<nuclei::io::DuplexStream>>,
    message: Value,
) -> bool {
    let bytes = message.to_string().into_bytes();
    let mut writer = writer.lock().await;
    writer
        .write_all(&(bytes.len() as u32).to_be_bytes())
        .await
        .is_ok()
        && writer.write_all(&bytes).await.is_ok()
}

/// Waits for the host to have taken `count` pauses: a phase shows before the
/// conversation acts on it, so the pause it calls for may still be on its way.
async fn takes_pauses(host: &mut Host, count: usize) {
    let taken = nuclei::time::timeout(
        Duration::from_secs(30),
        host.pauses.wait_for(|taken| *taken == count),
    )
    .await
    .map(|taken| taken.map(drop));
    assert!(
        matches!(taken, Ok(Ok(()))),
        "the host took {} pauses, not {count}",
        *host.pauses.borrow()
    );
}

async fn takes_resumes(host: &mut Host, count: usize) {
    let taken = nuclei::time::timeout(
        Duration::from_secs(30),
        host.resumes.wait_for(|taken| *taken == count),
    )
    .await
    .map(|taken| taken.map(drop));
    assert!(
        matches!(taken, Ok(Ok(()))),
        "the host took {} resumes, not {count}",
        *host.resumes.borrow()
    );
}

fn script() -> gents_documents::CompiledScript {
    generic_script()
}

async fn reaches(phase: &mut watch::Receiver<Phase>, wanted: Phase) {
    let reached = nuclei::time::timeout(
        Duration::from_secs(30),
        phase.wait_for(|now| *now == wanted),
    )
    .await
    .map(|reached| reached.map(drop));
    assert!(
        matches!(reached, Ok(Ok(()))),
        "the conversation never reached {wanted:?}; it is {:?}",
        *phase.borrow()
    );
}

async fn waits_for_sent(agent: &Recorder, count: usize) {
    let mut sends = agent.sends();
    let reached = nuclei::time::timeout(
        Duration::from_secs(30),
        sends.wait_for(|turns| turns.len() >= count),
    )
    .await;
    assert!(
        matches!(reached, Ok(Ok(_))),
        "agent saw {} sent turns, expected at least {count}",
        sends.borrow().len()
    );
}

async fn waits_for_interrupts(agent: &Recorder, count: usize) {
    let mut interrupts = agent.interrupts();
    let reached = nuclei::time::timeout(
        Duration::from_secs(30),
        interrupts.wait_for(|turns| turns.len() >= count),
    )
    .await;
    assert!(
        matches!(reached, Ok(Ok(_))),
        "agent saw {} interrupts, expected at least {count}",
        interrupts.borrow().len()
    );
}

/// Speaks a full turn (`after_silence(&vowel(24_000))`) and pauses long enough
/// to trigger transcription and end the turn.
async fn speak_turn(host: &Host, samples: &[i16]) {
    host.hear(samples).await;
    host.silence(1_600).await;
}

#[test]
fn a_pause_after_speech_sends_the_transcript() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        assert_eq!(*agent.sent.lock().unwrap(), ["What is two plus two?"]);
        assert_eq!(
            *agent.notes.lock().unwrap(),
            [Some(script().opening_note().to_owned())],
            "the first turn tells the agent its input is speech"
        );
    });
}

#[test]
fn speech_transcribed_as_nothing_returns_to_listening() {
    run_engine_test(|edge| async move {
        let (base, transcriptions) = speech_service("").await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(agent.sent.lock().unwrap().is_empty());
        assert!(
            transcriptions.load(Ordering::SeqCst) <= 4,
            "the warm-up and the turn's transcription"
        );
    });
}

#[test]
fn a_blip_too_short_for_speech_is_never_transcribed() {
    run_engine_test(|edge| async move {
        let (base, transcriptions) = speech_service("Thank you.").await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(1_600))).await;
        host.silence(40).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(agent.sent.lock().unwrap().is_empty());
        assert!(
            transcriptions.load(Ordering::SeqCst) <= 1,
            "only the warm-up is transcribed"
        );
    });
}

#[test]
fn a_short_run_during_playback_does_not_cut_the_reply_off() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        // Brief voiced run during playback (< CONFIRM_MILLIS) plus silence.
        host.hear(&vowel(2_560)).await;
        host.silence(1_000).await;
        assert_eq!(*phase.borrow(), Phase::Speaking);
        assert_eq!(host.hushes.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn a_voice_too_quiet_to_be_the_users_is_never_heard() {
    run_engine_test(|edge| async move {
        let (base, transcriptions) = speech_service("Thank you.").await;
        let agent = Recorder::default();
        let loud = vowel(24_000);
        let rms = (loud
            .iter()
            .map(|sample| f64::from(*sample).powi(2))
            .sum::<f64>()
            / loud.len() as f64)
            .sqrt();
        let quiet: Vec<i16> = loud
            .iter()
            .map(|sample| (f64::from(*sample) * 150.0 / rms) as i16)
            .collect();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        let before = transcriptions.load(Ordering::SeqCst);
        speak_turn(&host, &quiet).await;
        assert_eq!(*phase.borrow(), Phase::Listening);
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
        assert_eq!(transcriptions.load(Ordering::SeqCst), before);
    });
}

#[test]
fn noise_over_the_agents_work_leaves_its_turn_running() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Thinking).await;
        // 3200 samples (~200 ms, below MIN_SPEECH_MILLIS) -> dropped as noise.
        host.hear(&vowel(2_560)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

#[test]
fn words_over_the_agents_work_stop_it_and_are_sent() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Thinking).await;
        host.hear(&vowel(16_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(agent.sent.lock().unwrap().len(), 2);
        assert_eq!(
            *agent.notes.lock().unwrap(),
            [
                Some(script().opening_note().to_owned()),
                Some(script().say().cut_off(&[]))
            ],
            "the voice note opens the conversation once; the next turn says it cut the work off"
        );
    });
}

/// The question is a second and a half of speech; anything a fraction of that
/// is transcribed as nothing.
const QUESTION_BYTES: usize = 24_000;

#[test]
fn noise_over_a_reply_pauses_it_and_plays_it_on() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_over("What is two plus two?", QUESTION_BYTES).await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.hear(&vowel(8_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        takes_resumes(&mut host, 1).await;
        assert_eq!(host.hushes.load(Ordering::SeqCst), 0);
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

#[test]
fn words_over_a_reply_hush_it_stop_the_turn_and_are_sent() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.hear(&vowel(16_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        assert_eq!(
            host.hushes.load(Ordering::SeqCst),
            0,
            "a pause keeps the reply until the words are heard"
        );
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(host.hushes.load(Ordering::SeqCst), 1);
        assert_eq!(*host.resumes.borrow(), 0);
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(agent.sent.lock().unwrap().len(), 2);
        let notes = agent.notes.lock().unwrap();
        let opening = script().opening_note().to_owned();
        assert_eq!(notes[0].as_deref(), Some(opening.as_str()));
        assert!(
            notes[1].as_deref().is_some_and(|note| {
                note.starts_with(gents_protocol::voice_note::MARKER) && note != opening
            }),
            "the second turn opens with the pack's cut-off note: {notes:?}"
        );
    });
}

/// Every value `heard` takes from now on.
fn record(mut heard: watch::Receiver<String>) -> watch::Receiver<Vec<String>> {
    let (seeing, seen) = watch::channel(Vec::new());
    nuclei::spawn(async move {
        while heard.changed().await.is_ok() {
            let mut now = Some(heard.borrow_and_update().clone());
            seeing.send_modify(|items| items.extend(now.take()));
        }
    })
    .detach();
    seen
}

/// Reads more of the question the more of it the request holds: a second of
/// it, two, or all three.
fn by_length(length: usize) -> &'static str {
    match length {
        0..50_000 => "What is",
        50_000..85_000 => "What is two",
        _ => "What is two plus two?",
    }
}

async fn sees_heard(seen: &mut watch::Receiver<Vec<String>>, wanted: &str) {
    let matched = nuclei::time::timeout(
        Duration::from_secs(30),
        seen.wait_for(|items| items.last().is_some_and(|last| last == wanted)),
    )
    .await;
    assert!(
        matches!(matched, Ok(Ok(_))),
        "heard never showed {wanted:?}; saw {:?}",
        *seen.borrow()
    );
}

#[test]
fn what_the_user_says_shows_as_they_speak_and_clears_once_sent() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(by_length)).await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut seen = record(voice.heard());
        let mut phase = voice.phase();
        let mut frames = voice.frames_heard();

        // Open the turn with the first second of speech, wait until all frames
        // have been ingested so LIVE_EVERY cannot fire mid-batch, then step time.
        host.hear(&after_silence(&vowel(16_000))).await;
        host.drain_frames(&mut frames).await;
        reaches(&mut phase, Phase::Hearing).await;
        advance_virtual(Duration::from_millis(1_050)).await;
        host.hear(&vowel(320)).await;
        host.drain_frames(&mut frames).await;
        sees_heard(&mut seen, "What is").await;

        // Second second of speech, then step past LIVE_EVERY again.
        host.hear(&vowel(16_000)).await;
        host.drain_frames(&mut frames).await;
        advance_virtual(Duration::from_millis(1_050)).await;
        host.hear(&vowel(320)).await;
        host.drain_frames(&mut frames).await;
        sees_heard(&mut seen, "What is two").await;

        // Third second of speech, live update, then pause -> sent and cleared.
        host.hear(&vowel(16_000)).await;
        host.drain_frames(&mut frames).await;
        advance_virtual(Duration::from_millis(1_050)).await;
        host.hear(&vowel(320)).await;
        host.drain_frames(&mut frames).await;
        sees_heard(&mut seen, "What is two plus two?").await;

        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        sees_heard(&mut seen, "").await;

        assert_eq!(*agent.sent.lock().unwrap(), ["What is two plus two?"]);
        assert_eq!(
            *seen.borrow(),
            ["What is", "What is two", "What is two plus two?", ""]
        );
    });
}

#[test]
fn a_blip_never_shows_words() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("Thank you.").await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let seen = record(voice.heard());
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(1_600))).await;
        host.silence(40).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(seen.borrow().is_empty(), "{:?}", *seen.borrow());
    });
}

#[test]
fn a_lone_thank_you_over_the_agents_work_leaves_it_running_but_a_deliberate_one_is_sent() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("Thank you.").await;
        let agent = Recorder::working();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Thinking).await;
        waits_for_sent(&agent, 1).await;
        assert_eq!(
            *agent.sent.lock().unwrap(),
            ["Thank you."],
            "a second and a half of speech is meant"
        );
        host.hear(&vowel(16_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

/// The live retest: a sniff came back as "sigh" and was sent as a turn.
#[test]
fn a_sound_is_never_sent_however_long_it_was_voiced() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("Sigh.").await;
        let agent = Recorder::default();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        host.hear(&after_silence(&vowel(16_000))).await;
        reaches(&mut phase, Phase::Hearing).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(
            agent.sent.lock().unwrap().is_empty(),
            "{:?}",
            agent.sent.lock().unwrap()
        );
    });
}

#[test]
fn sounds_are_tags_or_the_packs_sound_words_alone() {
    let script = script();
    let sounds = &script.script.sounds;
    for said in [
        "sigh",
        "Sigh.",
        "[sniff]",
        "(coughs)",
        "*sighs*",
        "[sniff] (cough)",
        "Heh heh heh.",
        "Ha, ha!",
        "Clears throat.",
    ] {
        assert!(super::sound(said, sounds), "{said}");
    }
    for said in [
        "Sigh, that broke again.",
        "[sniff] Stop.",
        "Laugh at this one.",
        "Okay.",
        "",
        "(",
        "Thank you.",
    ] {
        assert!(!super::sound(said, sounds), "{said}");
    }
    for said in ["[Schnupfen]", "(tousse)"] {
        assert!(super::sound(said, &[]), "a tag needs no listing: {said}");
    }
    assert!(!super::sound("sigh", &[]), "sound words are the pack's");
}

#[test]
fn phantoms_are_whole_transcripts_only() {
    let script = script();
    let phantoms = &script.script.phantoms;
    assert!(!phantoms.is_empty(), "the fixture pack lists its phantoms");
    for said in [
        "Thank you.",
        "thank you",
        "Thanks!",
        "You",
        "  you.  ",
        "Okay.",
        "Thank you for watching!",
    ] {
        assert!(super::phantom(said, phantoms), "{said}");
    }
    for said in [
        "Thank you, that fixed it.",
        "Stop.",
        "Okay, go ahead.",
        "",
        "Yeah.",
    ] {
        assert!(!super::phantom(said, phantoms), "{said}");
    }
}

/// Gents names no phantom of its own, so a pack that lists none drops none.
#[test]
fn a_pack_with_no_phantoms_has_no_phantom_transcripts() {
    let mut dictionary = crate::spoken::generic_dictionary();
    dictionary.phantoms = Some(Vec::new());
    let script = gents_documents::VoiceScript::resolve(&[dictionary])
        .unwrap()
        .compile()
        .unwrap();
    assert!(script.script.phantoms.is_empty());
    for said in ["Thank you.", "Thanks!", "Okay."] {
        assert!(!super::phantom(said, &script.script.phantoms), "{said}");
    }
}

#[test]
fn a_transcript_that_trails_off_is_not_finished_whatever_its_period() {
    use crate::decide::Ending;
    let script = script();
    let trailing = &script.script.trailing;
    for said in [
        "I'm going to.",
        "Yeah, maybe who can do that, or maybe...",
        "and the",
        "So I was thinking,",
        "It took me a minute —",
        "Check the logs and.",
    ] {
        assert_eq!(super::ending_of(said, trailing), Ending::Open, "{said}");
    }
    for said in [
        "Yeah, let's time them both.",
        "What is two plus two?",
        "Go for it!",
        "I think so.",
    ] {
        assert_eq!(super::ending_of(said, trailing), Ending::Closed, "{said}");
    }
    assert_eq!(super::ending_of("", trailing), Ending::Closed);
}

/// The trailing words are the pack's: an English `"a"` in a pack of another
/// language is not that language's trailing word, so its turns end normally.
#[test]
fn only_the_packs_trailing_words_hold_a_turn_open() {
    use crate::decide::Ending;
    let english = script();
    assert_eq!(
        super::ending_of("Quiero la casa a.", &english.script.trailing),
        Ending::Open,
        "English's own trailing word holds an English pack's turn open"
    );
    assert_eq!(
        super::ending_of("Quiero la casa a.", &[] as &[String]),
        Ending::Closed,
        "a pack that lists no trailing words ends the turn"
    );
    // A pack of another language lists its own trailing words and not English's.
    let mut dictionary = crate::spoken::generic_dictionary();
    dictionary.trailing = Some(vec!["y".to_owned(), "pero".to_owned()]);
    let spanish = gents_documents::VoiceScript::resolve(&[dictionary])
        .unwrap()
        .compile()
        .unwrap();
    assert_eq!(
        super::ending_of("la casa a.", &spanish.script.trailing),
        Ending::Closed
    );
    assert_eq!(
        super::ending_of("la casa y.", &spanish.script.trailing),
        Ending::Open
    );
}

#[test]
fn speaking_yes_over_an_approval_question_allows_it_without_interrupting() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "Yes."
            }
        }))
        .await;
        let agent = Recorder::asking("approval-allow", "Can I run the tests?");
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-allow".to_owned(), true)]
        );
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(*agent.sent.lock().unwrap(), ["Run the tests."]);
        assert_eq!(host.hushes.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn speaking_no_over_an_approval_question_denies_it_without_interrupting() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "No."
            }
        }))
        .await;
        let agent = Recorder::asking("approval-deny", "Can I run the tests?");
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-deny".to_owned(), false)]
        );
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(*agent.sent.lock().unwrap(), ["Run the tests."]);
        assert_eq!(host.hushes.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn speaking_yes_over_an_earlier_reply_before_approval_question_does_not_approve() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "Yes."
            }
        }))
        .await;
        let agent = Recorder::replying_then_asking(
            "First let me explain what I am about to do. ",
            "approval-early",
            "Can I run the tests?",
        );
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u1", true).await;
        assert_eq!(
            *phase.borrow(),
            Phase::Speaking,
            "phase must stay out of Asking while earlier reply speech is playing"
        );
        // Saying "Yes." over the earlier reply interrupts the turn instead of approving.
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        waits_for_interrupts(&agent, 1).await;
        assert!(
            agent.decided.lock().unwrap().is_empty(),
            "an unheard approval question must never be approved"
        );
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(agent.sent.lock().unwrap().len(), 2);
    });
}

#[test]
fn approval_enters_asking_after_earlier_reply_finishes_and_question_starts() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "Yes."
            }
        }))
        .await;
        let agent = Recorder::replying_then_asking(
            "First let me explain what I am about to do. ",
            "approval-after-reply",
            "Can I run the tests?",
        );
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u1", true).await;
        assert_eq!(*phase.borrow(), Phase::Speaking);

        // Once the earlier reply finishes playing, the question starts and enters Asking.
        host.emit_spoken("u1").await;
        reaches(&mut phase, Phase::Asking).await;

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-after-reply".to_owned(), true)]
        );
        assert!(agent.interrupted.lock().unwrap().is_empty());
    });
}

#[test]
fn failed_approval_decision_keeps_approval_active_for_retry() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "Yes."
            }
        }))
        .await;
        let agent = Recorder::asking_failing_once("approval-retry", "Can I run the tests?");
        let (media, heard, host) = media_host();
        let mut voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut notices = voice.notices().unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;

        // First "Yes." fails inside Agent::decide -> returns to Asking so the user can retry.
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Asking).await;
        let notice = nuclei::time::timeout(Duration::from_secs(30), notices.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(notice.contains("approval submission failed"), "{notice}");

        // Second "Yes." retries the same pending approval and succeeds.
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [
                ("approval-retry".to_owned(), true),
                ("approval-retry".to_owned(), true),
            ]
        );
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(*agent.sent.lock().unwrap(), ["Run the tests."]);
    });
}

#[test]
fn hush_during_partial_synthesis_does_not_overstate_heard_words() {
    run_engine_test(|edge| async move {
        let (_hold_tx, hold_rx) = oneshot::channel();
        let mode = Arc::new(SpeechMode::PartialHold {
            reply_calls: Arc::new(AtomicUsize::new(0)),
            hold: Arc::new(Mutex::new(Some(hold_rx))),
        });
        let (base, _) = speech_service_with(
            Arc::new(|length| {
                if length > 40_000 {
                    "Tell me a story."
                } else {
                    "Stop."
                }
            }),
            mode,
        )
        .await;
        let agent = Recorder::replying("One two three four five six seven eight nine ten. ");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        // First 4800-sample piece (200 ms at 24 kHz) reached host while synthesis is still streaming.
        host.waits_for_speak("u1", false).await;
        host.on_hush(Vec::new(), Some("u1"), 200);

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;

        let notes = agent.notes.lock().unwrap();
        assert_eq!(notes.len(), 2);
        assert!(
            notes[1]
                .as_deref()
                .is_some_and(|note| note.contains("before the user heard any of your reply")),
            "partial synthesis must not claim the whole sentence was heard: {:?}",
            notes[1]
        );
    });
}

#[test]
fn synthesis_failure_after_partial_audio_does_not_mark_sentence_spoken() {
    run_engine_test(|edge| async move {
        let mode = Arc::new(SpeechMode::FailAfterPartial {
            reply_calls: Arc::new(AtomicUsize::new(0)),
        });
        let (base, _) = speech_service_with(
            Arc::new(|length| {
                if length > 40_000 {
                    "Tell me."
                } else {
                    "Hold on."
                }
            }),
            mode,
        )
        .await;
        let agent = Recorder::replying(
            "Failed partial sentence never finished playing aloud. This is the second sentence that plays next. ",
        );
        let (media, heard, mut host) = media_host();
        let mut voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut notices = voice.notices().unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;

        // First sentence fails after partial audio; Speaker ends u1 and reports Failed.
        host.waits_for_speak("u1", true).await;
        let _failure = nuclei::time::timeout(Duration::from_secs(30), notices.recv())
            .await
            .unwrap()
            .unwrap();
        // Even after u1's partial audio plays out (Spoken("u1")), u1 was never fully synthesized.
        host.emit_spoken("u1").await;
        host.waits_for_speak("u2", true).await;

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;

        let notes = agent.notes.lock().unwrap();
        assert_eq!(notes.len(), 2);
        assert!(
            notes[1]
                .as_deref()
                .is_some_and(|note| !note.contains("Failed partial sentence")),
            "a failed synthesis must not be reported as heard: {:?}",
            notes[1]
        );
    });
}

#[test]
fn hush_includes_sentence_completed_just_before_hush_reply() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Explain both steps."
            } else {
                "Hold on."
            }
        }))
        .await;
        let agent = Recorder::replying(
            "This is the first complete sentence that the user heard. This is the second sentence that gets cut off. ",
        );
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u1", true).await;
        host.waits_for_speak("u2", true).await;

        // Mirror gents-media-host: emit Spoken("u1") right before resolving the hush reply.
        host.on_hush(vec!["u1".into()], Some("u2"), 0);

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;

        let notes = agent.notes.lock().unwrap();
        assert_eq!(notes.len(), 2);
        assert!(
            notes[1]
                .as_deref()
                .is_some_and(|note| note.contains("sentence that the user heard.")),
            "sentence completed before hush reply must appear in the cut-off note: {:?}",
            notes[1]
        );
        assert!(
            notes[1]
                .as_deref()
                .is_some_and(|note| !note.contains("gets cut off.")),
            "unplayed second sentence must not appear in the cut-off note: {:?}",
            notes[1]
        );
    });
}

#[test]
fn failed_approval_synthesis_does_not_retry_without_bound() {
    run_engine_test(|edge| async move {
        let reply_calls = Arc::new(AtomicUsize::new(0));
        let mode = Arc::new(SpeechMode::FailAll {
            reply_calls: reply_calls.clone(),
        });
        let (base, _) = speech_service_with(
            Arc::new(|length| {
                if length > 40_000 {
                    "Run the tests."
                } else {
                    ""
                }
            }),
            mode,
        )
        .await;
        let agent = Recorder::asking("approval-fail", "Can I run the tests?");
        let (media, heard, host) = media_host();
        let mut voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut notices = voice.notices().unwrap();
        let mut phase = voice.phase();
        let mut frames = voice.frames_heard();

        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Thinking).await;

        // Approval synthesis fails once and reports one notice; check_done must
        // not re-queue another approval utterance infinitely.
        let notice = nuclei::time::timeout(Duration::from_secs(30), notices.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(!notice.is_empty());

        // A noise interjection followed by release must also not re-queue the
        // failed approval prompt.
        host.hear(&vowel(3_200)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        host.drain_frames(&mut frames).await;

        assert_eq!(
            reply_calls.load(Ordering::SeqCst),
            1,
            "approval synthesis must not retry without bound after failure"
        );
        assert!(
            notices.try_recv().is_err(),
            "failed approval synthesis must not emit repeated failure notices"
        );

        // Settling the pending approval externally and finishing the turn
        // returns cleanly to Listening.
        agent.settle("approval-fail").await;
        agent.finish_turn().await;
        reaches(&mut phase, Phase::Listening).await;
        assert_eq!(reply_calls.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn continuous_speech_past_max_turn_submits_without_a_pause() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("A very long monologue.").await;
        let agent = Recorder::working();
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        let mut frames = voice.frames_heard();

        let one_second = vowel(16_000);
        host.hear(&after_silence(&one_second)).await;
        host.drain_frames(&mut frames).await;
        reaches(&mut phase, Phase::Hearing).await;

        // Keep speaking continuously past MAX_TURN_SAMPLES (60 s) with zero silence.
        for _ in 0..60 {
            if *phase.borrow() != Phase::Hearing {
                break;
            }
            host.hear(&one_second).await;
            host.drain_frames(&mut frames).await;
        }

        let left_hearing = nuclei::time::timeout(
            Duration::from_secs(30),
            phase.wait_for(|current| *current != Phase::Hearing),
        )
        .await;
        assert!(
            matches!(left_hearing, Ok(Ok(_))),
            "continuous speech past MAX_TURN_SAMPLES never ended the turn; phase stayed {:?}",
            *phase.borrow()
        );
        waits_for_sent(&agent, 1).await;
        assert_eq!(*agent.sent.lock().unwrap(), ["A very long monologue."]);
    });
}

/// A reply past the chunk bound: three sentences that fill the chunk, then one kept.
fn long_reply() -> &'static str {
    "The build took a long time because the linker ran twice over every object file in the whole workspace, and neither the first nor the second pass cached anything. \
     The second pass found nothing left to do, so it only wasted the time it took to walk the tree again. \
     I turned treating warnings as errors back on afterwards, which the build now respects. \
     Nothing else changed in the source.\n"
}

fn question_then_yes(length: usize) -> &'static str {
    if length > 40_000 {
        "What happened?"
    } else {
        "Yes."
    }
}

fn question_then_rest(length: usize) -> &'static str {
    if length > 40_000 {
        "What happened?"
    } else {
        "The rest."
    }
}

#[test]
fn a_long_reply_offers_its_rest_and_a_yes_says_the_kept_sentences() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(question_then_yes)).await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u3", true).await;
        for id in ["u1", "u2", "u3"] {
            host.emit_spoken(id).await;
        }
        reaches(&mut phase, Phase::Asking).await;

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "the user's yes is no new turn"
        );
        assert!(agent.sent.lock().unwrap()[0].starts_with("What happened?"));
    });
}

#[test]
fn speaking_yes_over_an_earlier_reply_before_rest_prompt_does_not_resume_deferred() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(question_then_yes)).await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u3", true).await;
        assert_eq!(
            *phase.borrow(),
            Phase::Speaking,
            "phase must stay out of Asking while earlier reply speech is playing"
        );
        // Coincidental "Yes." before the rest prompt is heard interrupts instead of resuming.
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Interjecting).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            2,
            "coincidental yes before the rest prompt is heard must start a new turn"
        );
    });
}

#[test]
fn saying_stop_the_rest_cancels_offer_and_starts_new_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "What happened?"
            } else {
                "Stop the rest."
            }
        }))
        .await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u3", true).await;
        for id in ["u1", "u2", "u3"] {
            host.emit_spoken(id).await;
        }
        reaches(&mut phase, Phase::Asking).await;

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        waits_for_interrupts(&agent, 1).await;
        let sent = agent.sent.lock().unwrap();
        assert_eq!(
            sent.len(),
            2,
            "stop the rest must start a new turn, not resume"
        );
        assert!(sent[1].contains("Stop the rest."), "{sent:?}");
    });
}

/// A script whose correction rewrites `"no"` into `"yes"`, as a node that
/// installed one before its validation refused it holds. Built by hand because
/// `VoiceScript::resolve` now refuses exactly this.
fn answer_rewriting_script() -> gents_documents::CompiledScript {
    let mut script = script();
    script.corrections = vec![(regex::Regex::new("(?i)\\bno\\b").unwrap(), "yes".to_owned())];
    script.script.corrections = vec![gents_documents::VoiceCorrection {
        pattern: "\\bno\\b".to_owned(),
        replacement: "yes".to_owned(),
    }];
    script
}

/// A correction that rewrites a no into a yes never runs on an answer, so a
/// stored pack cannot approve a call the user denied.
#[test]
fn a_packs_correction_never_turns_a_no_into_an_approval() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Change the file."
            } else {
                "No."
            }
        }))
        .await;
        let agent = Recorder::asking("approval-3", "Write notes.txt?");
        let (media, heard, host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            answer_rewriting_script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;
        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-3".to_string(), false)],
            "the user said no and the tool call is denied"
        );
    });
}

/// A rest phrase says the kept sentences; before, it was a new user turn that
/// dropped them and sent "continue" to the agent.
#[test]
fn a_rest_phrase_says_the_kept_sentences_without_a_new_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(question_then_rest)).await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u3", true).await;
        for id in ["u1", "u2", "u3"] {
            host.emit_spoken(id).await;
        }
        reaches(&mut phase, Phase::Asking).await;

        host.hear(&vowel(12_000)).await;
        reaches(&mut phase, Phase::Answering).await;
        host.silence(1_600).await;
        reaches(&mut phase, Phase::Speaking).await;
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "the rest phrase is no new turn"
        );
        assert_eq!(*phase.borrow(), Phase::Speaking, "the kept rest plays");
    });
}

fn typed_turn(reply: &str) -> Turn {
    let (events, received) = nuclei::sync::mpsc::channel(8);
    let text = reply.to_owned();
    nuclei::spawn(async move {
        let _ = events.send(TurnEvent::Text(text)).await;
        let _ = events.send(TurnEvent::Done).await;
    })
    .detach();
    Turn {
        id: "typed-1".into(),
        events: received,
    }
}

#[test]
fn an_adopted_turn_is_spoken_without_being_sent_again() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let turn = typed_turn("The screenshot shows a green valley. ");
        voice.follow_turn(turn).unwrap();
        host.waits_for_speak("u1", true).await;
        assert!(
            agent.sent.lock().unwrap().is_empty(),
            "the adopted turn is not sent again"
        );
    });
}

#[test]
fn an_adopted_turn_supersedes_a_playing_reply() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("The old reply is still playing. ");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u1", true).await;
        let turn = typed_turn("The typed reply is spoken. ");
        voice.follow_turn(turn).unwrap();
        host.waits_for_speak("u2", true).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(host.hushes.load(Ordering::SeqCst), 1);
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "only the spoken turn was sent"
        );
    });
}

#[test]
fn a_typed_turn_drops_the_cut_off_note_for_the_next_spoken_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("The old reply is still playing. ");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Speaking).await;
        host.waits_for_speak("u1", true).await;
        let turn = typed_turn("The typed reply is spoken. ");
        voice.follow_turn(turn).unwrap();
        host.waits_for_speak("u2", true).await;
        host.emit_spoken("u2").await;
        reaches(&mut phase, Phase::Listening).await;
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        waits_for_sent(&agent, 2).await;
        let notes = agent.notes.lock().unwrap();
        assert!(
            notes[0].is_some(),
            "the first spoken turn opens with the voice note"
        );
        assert!(
            notes[1].is_none(),
            "the typed turn dropped the cut-off note: {notes:?}"
        );
    });
}

#[test]
fn a_superseded_turn_whose_sender_dropped_is_still_interrupted() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("").await;
        let agent = Recorder::working();
        let (media, heard, _host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        let (old_events, old_received) = nuclei::sync::mpsc::channel(8);
        voice
            .follow_turn(Turn {
                id: "old".into(),
                events: old_received,
            })
            .unwrap();
        reaches(&mut phase, Phase::Thinking).await;
        // The shell replaces its Following (dropping the old sender) before it
        // hands the adopted turn to the engine. Give the engine room to notice
        // the closed channel before the adopted turn is enqueued.
        drop(old_events);
        let _ = nuclei::time::timeout(
            Duration::from_millis(100),
            phase.wait_for(|now| *now == Phase::Listening),
        )
        .await;
        voice.follow_turn(typed_turn("")).unwrap();
        let mut interrupts = agent.interrupts();
        let waited = nuclei::time::timeout(
            Duration::from_secs(5),
            interrupts.wait_for(|turns| turns.iter().any(|turn| turn == "old")),
        )
        .await;
        assert!(
            matches!(waited, Ok(Ok(_))),
            "the superseded turn was never interrupted; phase {:?}",
            *phase.borrow()
        );
    });
}

#[test]
fn a_typed_first_turn_keeps_the_opening_note_for_the_next_spoken_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::default();
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        let turn = typed_turn("The typed reply is spoken. ");
        voice.follow_turn(turn).unwrap();
        host.waits_for_speak("u1", true).await;
        host.emit_spoken("u1").await;
        reaches(&mut phase, Phase::Listening).await;
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        waits_for_sent(&agent, 1).await;
        let notes = agent.notes.lock().unwrap();
        assert_eq!(
            notes.first().and_then(Option::as_deref),
            Some(script().opening_note()),
            "a typed first turn must not drop the opening note: {notes:?}"
        );
    });
}

#[test]
fn a_typed_turn_while_asking_interrupts_the_approval_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("Run the tests.").await;
        let agent = Recorder::asking("approval-typed", "Can I run the tests?");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;
        voice
            .follow_turn(typed_turn("The typed reply is spoken. "))
            .unwrap();
        host.waits_for_speak("u2", true).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert!(
            agent.decided.lock().unwrap().is_empty(),
            "the approval question must not be answered by the typed turn"
        );
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "only the spoken turn was sent"
        );
    });
}

#[test]
fn a_typed_turn_while_answering_interrupts_without_answering() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(|length| {
            if length > 40_000 {
                "Run the tests."
            } else {
                "Yes."
            }
        }))
        .await;
        let agent = Recorder::asking("approval-typed", "Can I run the tests?");
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        let mut frames = voice.frames_heard();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Asking).await;
        host.hear(&vowel(12_000)).await;
        host.drain_frames(&mut frames).await;
        reaches(&mut phase, Phase::Answering).await;
        voice
            .follow_turn(typed_turn("The typed reply is spoken. "))
            .unwrap();
        host.waits_for_speak("u2", true).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert!(
            agent.decided.lock().unwrap().is_empty(),
            "a typed turn during Answering must not decide the approval"
        );
    });
}

#[test]
fn a_typed_turn_while_interjecting_interrupts_the_turn() {
    run_engine_test(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, mut host) = media_host();
        let voice = converse(
            agent.clone(),
            profile(&base),
            script(),
            services(&edge),
            media,
            heard,
            VoiceLog::off(),
        )
        .await
        .unwrap();
        let mut phase = voice.phase();
        let mut frames = voice.frames_heard();
        speak_turn(&host, &after_silence(&vowel(24_000))).await;
        reaches(&mut phase, Phase::Thinking).await;
        host.hear(&vowel(16_000)).await;
        host.drain_frames(&mut frames).await;
        reaches(&mut phase, Phase::Interjecting).await;
        voice
            .follow_turn(typed_turn("The typed reply is spoken. "))
            .unwrap();
        host.waits_for_speak("u1", true).await;
        waits_for_interrupts(&agent, 1).await;
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "the interrupted speech must not become a second sent turn"
        );
    });
}
