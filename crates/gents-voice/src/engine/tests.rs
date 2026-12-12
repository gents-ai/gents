use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use gents_documents::{VoiceProfile, VoiceSpeech, VoiceTranscription, VoiceTurn};
use nuclei::io::{AsyncReadExt, AsyncWriteExt};
use nuclei::net::TcpListener;
use nuclei::sync::watch;
use serde_json::{json, Value};

use edge::Edge;

use super::converse;
use crate::decide::Phase;
use crate::log::VoiceLog;
use crate::media::{HeardQueue, Media};
use crate::speech::Services;
use crate::spoken::generic_script;
use crate::test_support::Recorder;

/// Speech services on the test's paused runtime.
fn services(edge: &Edge) -> Services {
    Services::new(edge.clone()).unwrap()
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

/// A speech service whose transcriptions read what `read` makes of their
/// length; it counts them.
async fn speech_service_reading(read: Reading) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let transcriptions = Arc::new(AtomicUsize::new(0));
    let counted = transcriptions.clone();
    nuclei::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let counted = counted.clone();
            let read = read.clone();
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
                    let body = if head.contains("/transcriptions") {
                        counted.fetch_add(1, Ordering::SeqCst);
                        json!({ "text": read(length) }).to_string().into_bytes()
                    } else {
                        vec![0; 9600]
                    };
                    buffer.drain(..head_end + length);
                    let reply =
                        format!("HTTP/1.1 200 OK\r\ncontent-length: {}\r\n\r\n", body.len());
                    if socket.write_all(reply.as_bytes()).await.is_err()
                        || socket.write_all(&body).await.is_err()
                    {
                        return;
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

struct Host {
    hushes: Arc<AtomicUsize>,
    /// How many pauses it has taken.
    pauses: watch::Receiver<usize>,
    resumes: Arc<AtomicUsize>,
    /// How many frames it has sent.
    frames: watch::Receiver<usize>,
}

/// Half a second of silence, then `speech`.
fn after_silence(speech: &[i16]) -> Vec<i16> {
    let mut audio = vec![0; 8_000];
    audio.extend_from_slice(speech);
    audio
}

/// A media host that hears `audio`, then silence, one 20 ms frame each 20 ms,
/// and answers every call; it never reports an utterance spoken.
fn media_host(audio: Vec<i16>) -> (Media, HeardQueue, Host) {
    let (engine_side, host_side) = nuclei::io::duplex(1 << 20);
    let (engine_read, engine_write) = nuclei::io::split(engine_side);
    let (mut host_read, host_write) = nuclei::io::split(host_side);
    let host_write = Arc::new(nuclei::sync::Mutex::new(host_write));
    let frames_write = host_write.clone();
    let hushes = Arc::new(AtomicUsize::new(0));
    let hushed = hushes.clone();
    let (paused, pauses) = watch::channel(0);
    let resumes = Arc::new(AtomicUsize::new(0));
    let resumed = resumes.clone();
    let (frames_sent, frames) = watch::channel(0);
    nuclei::spawn(async move {
        let mut opened = false;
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
                "hush" => {
                    hushed.fetch_add(1, Ordering::SeqCst);
                    json!({ "utterance": null, "playedMillis": 0 })
                }
                "pause" => {
                    paused.send_modify(|taken| *taken += 1);
                    json!(null)
                }
                "resume" => {
                    resumed.fetch_add(1, Ordering::SeqCst);
                    json!(null)
                }
                _ => json!({}),
            };
            send(
                &host_write,
                json!({ "id": call["id"], "result": result, "error": null }),
            )
            .await;
            if !opened && call["operation"]["command"] == "open" {
                opened = true;
                let frames_write = frames_write.clone();
                let audio = audio.clone();
                let frames_sent = frames_sent.clone();
                nuclei::spawn(async move {
                    let mut tick = nuclei::time::interval(Duration::from_millis(20));
                    let mut offset = 0;
                    loop {
                        tick.tick().await;
                        let frame: Vec<i16> = (offset..offset + 320)
                            .map(|at| audio.get(at).copied().unwrap_or(0))
                            .collect();
                        offset += 320;
                        let bytes: Vec<u8> = frame
                            .iter()
                            .flat_map(|sample| sample.to_le_bytes())
                            .collect();
                        let pcm = base64::engine::general_purpose::STANDARD.encode(bytes);
                        if !send(
                            &frames_write,
                            json!({ "event": "heard", "token": "voice", "pcm": pcm }),
                        )
                        .await
                        {
                            return;
                        }
                        frames_sent.send_modify(|sent| *sent += 1);
                    }
                })
                .detach();
            }
        }
    })
    .detach();
    let (media, heard) = Media::connect(engine_read, engine_write);
    (
        media,
        heard,
        Host {
            hushes,
            pauses,
            resumes,
            frames,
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

#[test]
fn a_pause_after_speech_sends_the_transcript() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(24_000)));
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
        reaches(&mut phase, Phase::Hearing).await;
        reaches(&mut phase, Phase::Listening).await;
        assert_eq!(*agent.sent.lock().unwrap(), ["What is two plus two?"]);
        assert_eq!(
            *agent.notes.lock().unwrap(),
            [Some(script().script.opening_note())],
            "the first turn tells the agent its input is speech"
        );
    });
}

#[test]
fn speech_transcribed_as_nothing_returns_to_listening() {
    edge::testing::paused(|edge| async move {
        let (base, transcriptions) = speech_service("").await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(24_000)));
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
        reaches(&mut phase, Phase::Hearing).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(agent.sent.lock().unwrap().is_empty());
        // Live every second while the turn is open: twice over a second and a half.
        assert!(
            transcriptions.load(Ordering::SeqCst) <= 4,
            "the warm-up, two live and the turn's one transcription"
        );
    });
}

#[test]
fn a_blip_too_short_for_speech_is_never_transcribed() {
    edge::testing::paused(|edge| async move {
        let (base, transcriptions) = speech_service("Thank you.").await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(1_600)));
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
        reaches(&mut phase, Phase::Hearing).await;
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
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let mut audio = after_silence(&vowel(24_000));
        audio.resize(16_000 * 6, 0);
        audio.extend_from_slice(&vowel(4_480));
        let (media, heard, mut host) = media_host(audio);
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
        reaches(&mut phase, Phase::Speaking).await;
        let blip_heard = nuclei::time::timeout(
            Duration::from_secs(30),
            host.frames.wait_for(|sent| *sent >= 400),
        )
        .await;
        assert!(
            blip_heard.is_ok(),
            "the host sent the blip and a second after it"
        );
        assert_eq!(*phase.borrow(), Phase::Speaking);
        assert_eq!(host.hushes.load(Ordering::SeqCst), 0);
    });
}

/// `speech`, then from six seconds on `interjection`.
fn question_then(interjection: &[i16]) -> Vec<i16> {
    let mut audio = after_silence(&vowel(24_000));
    audio.resize(16_000 * 6, 0);
    audio.extend_from_slice(interjection);
    audio
}

async fn two_seconds_after_the_interjection(host: &mut Host) {
    // The interjection ends at 7 s, frame 350; 20 ms frames.
    let heard = nuclei::time::timeout(
        Duration::from_secs(30),
        host.frames.wait_for(|sent| *sent >= 450),
    )
    .await;
    assert!(
        heard.is_ok(),
        "the host sent the interjection and two seconds after it"
    );
}

#[test]
fn a_voice_too_quiet_to_be_the_users_is_never_heard() {
    edge::testing::paused(|edge| async move {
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
        let (media, heard, mut host) = media_host(question_then(&quiet));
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
        let phase = voice.phase();
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(*phase.borrow(), Phase::Listening);
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
        assert!(
            transcriptions.load(Ordering::SeqCst) <= 4,
            "the warm-up, and the question twice live and at its pause"
        );
    });
}

#[test]
fn noise_over_the_agents_work_leaves_its_turn_running() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, mut host) = media_host(question_then(&vowel(3_200)));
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
        reaches(&mut phase, Phase::Thinking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(*phase.borrow(), Phase::Thinking);
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

#[test]
fn words_over_the_agents_work_stop_it_and_are_sent() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::working();
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Thinking).await;
        reaches(&mut phase, Phase::Interjecting).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(agent.sent.lock().unwrap().len(), 2);
        assert_eq!(
            *agent.notes.lock().unwrap(),
            [
                Some(script().script.opening_note()),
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
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_over("What is two plus two?", QUESTION_BYTES).await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let (media, heard, mut host) = media_host(question_then(&vowel(8_000)));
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
        reaches(&mut phase, Phase::Speaking).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(*phase.borrow(), Phase::Speaking);
        assert_eq!(host.resumes.load(Ordering::SeqCst), 1);
        assert_eq!(host.hushes.load(Ordering::SeqCst), 0);
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

#[test]
fn words_over_a_reply_hush_it_stop_the_turn_and_are_sent() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("What is two plus two?").await;
        let agent = Recorder::replying("Two plus two is four, and that is the whole answer. ");
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Speaking).await;
        reaches(&mut phase, Phase::Interjecting).await;
        takes_pauses(&mut host, 1).await;
        assert_eq!(
            host.hushes.load(Ordering::SeqCst),
            0,
            "a pause keeps the reply until the words are heard"
        );
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(host.hushes.load(Ordering::SeqCst), 1);
        assert_eq!(host.resumes.load(Ordering::SeqCst), 0);
        assert_eq!(*agent.interrupted.lock().unwrap(), ["turn"]);
        assert_eq!(agent.sent.lock().unwrap().len(), 2);
        let notes = agent.notes.lock().unwrap();
        let opening = script().script.opening_note();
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
fn record(mut heard: watch::Receiver<String>) -> Arc<std::sync::Mutex<Vec<String>>> {
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seeing = seen.clone();
    nuclei::spawn(async move {
        while heard.changed().await.is_ok() {
            let now = heard.borrow_and_update().clone();
            seeing.lock().unwrap().push(now);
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

#[test]
fn what_the_user_says_shows_as_they_speak_and_clears_once_sent() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(by_length)).await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(48_000)));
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
        reaches(&mut phase, Phase::Hearing).await;
        reaches(&mut phase, Phase::Listening).await;
        assert_eq!(*agent.sent.lock().unwrap(), ["What is two plus two?"]);
        assert_eq!(
            *seen.lock().unwrap(),
            ["What is", "What is two", "What is two plus two?", ""]
        );
    });
}

#[test]
fn a_blip_never_shows_words() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("Thank you.").await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(1_600)));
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
        reaches(&mut phase, Phase::Hearing).await;
        reaches(&mut phase, Phase::Listening).await;
        assert!(
            seen.lock().unwrap().is_empty(),
            "{:?}",
            seen.lock().unwrap()
        );
    });
}

#[test]
fn a_lone_thank_you_over_the_agents_work_leaves_it_running_but_a_deliberate_one_is_sent() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("Thank you.").await;
        let agent = Recorder::working();
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Thinking).await;
        reaches(&mut phase, Phase::Interjecting).await;
        // The turn was sent before what interjects was heard.
        assert_eq!(
            *agent.sent.lock().unwrap(),
            ["Thank you."],
            "a second and a half of speech is meant"
        );
        two_seconds_after_the_interjection(&mut host).await;
        reaches(&mut phase, Phase::Thinking).await;
        assert!(agent.interrupted.lock().unwrap().is_empty());
        assert_eq!(agent.sent.lock().unwrap().len(), 1);
    });
}

/// The live retest: a sniff came back as "sigh" and was sent as a turn.
#[test]
fn a_sound_is_never_sent_however_long_it_was_voiced() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service("Sigh.").await;
        let agent = Recorder::default();
        let (media, heard, _) = media_host(after_silence(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Hearing).await;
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
    dictionary.phantoms.clear();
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
    dictionary.trailing = vec!["y".to_owned(), "pero".to_owned()];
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
fn a_spoken_yes_answers_the_turns_approval() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_over("Yes.", QUESTION_BYTES).await;
        let agent = Recorder::asking("I need to change a file. ", "approval-1");
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Asking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-1".to_string(), true)]
        );
        assert_eq!(*phase.borrow(), Phase::Thinking, "the waiting turn runs on");
    });
}

#[test]
fn a_spoken_no_denies_the_turns_approval() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_over("No.", QUESTION_BYTES).await;
        let agent = Recorder::asking("I need to change a file. ", "approval-2");
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Asking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-2".to_string(), false)]
        );
    });
}

/// A reply past the chunk bound: two full sentences, then one more.
fn long_reply() -> &'static str {
    "The build took a long time because the linker ran twice over every object file in the whole workspace, and neither the first nor the second pass cached anything. \
     The second pass found nothing left to do, so it only wasted the time it took to walk the tree again. \
     I turned treating warnings as errors back on afterwards, which the build now respects. \
     Nothing else changed in the source.\n"
}

/// The question before the reply, and a yes to its rest offer.
fn question_then_yes(length: usize) -> &'static str {
    if length > 40_000 {
        "What happened?"
    } else {
        "Yes."
    }
}

#[test]
fn a_long_reply_offers_its_rest_and_a_yes_says_the_kept_sentences() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(question_then_yes)).await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Asking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "the user's yes is no new turn"
        );
        assert_eq!(*phase.borrow(), Phase::Speaking, "the kept rest plays");
        assert!(agent.sent.lock().unwrap()[0].starts_with("What happened?"));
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

/// Finding 1: a correction that rewrites a no into a yes never runs on an
/// answer, so a stored pack cannot approve a call the user denied.
#[test]
fn a_packs_correction_never_turns_a_no_into_an_approval() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_over("No.", QUESTION_BYTES).await;
        let agent = Recorder::asking("I need to change a file. ", "approval-3");
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Asking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(
            *agent.decided.lock().unwrap(),
            [("approval-3".to_string(), false)],
            "the user said no and the tool call is denied"
        );
    });
}

/// Finding 4: a rest phrase says the kept sentences; before, it was a new user
/// turn that dropped them and sent "continue" to the agent.
#[test]
fn a_rest_phrase_says_the_kept_sentences_without_a_new_turn() {
    edge::testing::paused(|edge| async move {
        let (base, _) = speech_service_reading(Arc::new(question_then_rest)).await;
        let agent = Recorder::replying(long_reply());
        let (media, heard, mut host) = media_host(question_then(&vowel(16_000)));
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
        reaches(&mut phase, Phase::Asking).await;
        two_seconds_after_the_interjection(&mut host).await;
        assert_eq!(
            agent.sent.lock().unwrap().len(),
            1,
            "the rest phrase is no new turn"
        );
        assert_eq!(*phase.borrow(), Phase::Speaking, "the kept rest plays");
    });
}

/// The question before a long reply, and "the rest" to its offer.
fn question_then_rest(length: usize) -> &'static str {
    if length > 40_000 {
        "What happened?"
    } else {
        "The rest."
    }
}
