use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use edge::Edge;
use gents_documents::VoiceProfile;
use nuclei::sync::{mpsc, oneshot, watch};
use nuclei::task::Task;
use nuclei::time::Instant;
use rapidhash::RapidHashMap;
use regex::{Regex, RegexBuilder};

use crate::decide::{self, Action, Answer, Ending, Event, Pause, Phase, Playback, Run};
use crate::listen::{speech_span, Listener, Observation, RATE};
use crate::log::VoiceLog;
use crate::media::{Heard, HeardQueue, Media};
use crate::sentences::Sentences;
use crate::speaker::{Said, Speaker};
use crate::speech::Services;
use crate::VoiceError;
use gents_protocol::voice_note as note;

/// A voiced run over playing speech counts as the user once it lasts this
/// long; residual echo the media host leaves arrives in shorter runs.
const CONFIRM_MILLIS: u32 = 240;
/// A turn voiced for less than this is noise: a breath, a click or a blip of
/// echo, which transcription turns into words nobody said.
const MIN_SPEECH_MILLIS: u32 = 200;
/// Bluetooth headphones play audio this long after the device takes it, so
/// echo outlasts the reported end of playback by as much.
const OUTPUT_DELAY_MILLIS: u64 = 400;
/// A turn longer than this ends as if the user paused.
const MAX_TURN_SAMPLES: usize = RATE as usize * 60;
/// While the user speaks, what they said so far is transcribed again this
/// often, so it shows as they talk. One such transcription runs at a time.
const LIVE_EVERY: Duration = Duration::from_millis(1000);
/// What transcription makes of a cough, a click or silence ("Thank you." from
/// pure silence, every time), and backchannel that is no request. Said alone,
/// it never stops a reply or the agent's work, and a turn that voiced it for
/// less than `PHANTOM_VOICED_MILLIS` is dropped; said deliberately, it is sent.
const PHANTOMS: &[&str] = &[
    "thank you",
    "thank you very much",
    "thank you for watching",
    "thanks",
    "thanks for watching",
    "you",
    "bye",
    "okay",
    "ok",
    "oh",
    "uh",
    "um",
    "hmm",
    "mm",
    "mhm",
];
/// Saying "thank you" voices about half a second; a phantom comes from less.
const PHANTOM_VOICED_MILLIS: u32 = 400;
/// What transcription writes for a sound that was no speech: a sniff heard
/// over a reply came back as "sigh". Unlike a phantom, nobody says one of
/// these as a request, so a transcript of nothing else is never a turn.
const SOUNDS: &[&str] = &[
    "sigh",
    "sighs",
    "sniff",
    "sniffs",
    "sniffle",
    "sniffles",
    "cough",
    "coughs",
    "breath",
    "breathing",
    "inhale",
    "exhale",
    "laugh",
    "laughs",
    "laughter",
    "heh",
    "ha",
    "haha",
    "hah",
    "ahem",
    "clears throat",
];

/// Whether `text` is nothing but a phrase transcription invents from noise.
fn phantom(text: &str) -> bool {
    let heard = decide::words(text).join(" ");
    PHANTOMS.contains(&heard.as_str())
}

/// Whether `text` is nothing but sounds: tags transcription writes for them
/// ("[sniff]", "(coughs)", "*sighs*"), or one of `SOUNDS`, repeated or not
/// ("heh heh heh").
fn sound(text: &str) -> bool {
    if sound_tags_only(text) {
        return true;
    }
    let words = decide::words(text);
    let heard = words.join(" ");
    SOUNDS.contains(&heard.as_str())
        || words.len() > 1
            && words.iter().all(|word| *word == words[0])
            && SOUNDS.contains(&words[0].as_str())
}

/// Whether `text` holds tags in brackets, parentheses or asterisks and
/// nothing else that reads as a word.
fn sound_tags_only(text: &str) -> bool {
    let mut tagged = false;
    let mut close = None;
    for c in text.chars() {
        match close {
            Some(end) if c == end => {
                close = None;
                tagged = true;
            }
            Some(_) => {}
            None => match c {
                '[' => close = Some(']'),
                '(' => close = Some(')'),
                '*' => close = Some('*'),
                c if c.is_alphanumeric() => return false,
                _ => {}
            },
        }
    }
    tagged && close.is_none()
}

/// The agent a conversation talks to.
pub trait Agent: Send + Sync + 'static {
    /// Starts a user turn; its reply arrives on `Turn::events`.
    fn send(&self, text: String) -> impl Future<Output = Result<Turn, VoiceError>> + Send;
    /// Stops the turn.
    fn interrupt(&self, turn: String) -> impl Future<Output = Result<(), VoiceError>> + Send;
    /// Answers a tool approval the turn waits on.
    fn decide(
        &self,
        approval: String,
        allow: bool,
    ) -> impl Future<Output = Result<(), VoiceError>> + Send;
}

pub struct Turn {
    pub id: String,
    pub events: mpsc::Receiver<TurnEvent>,
}

pub enum TurnEvent {
    /// More of the reply's text.
    Text(String),
    /// The turn waits on a tool approval; `question` reads as "Can I …?".
    Approval { id: String, question: String },
    /// That approval was answered elsewhere or expired.
    Settled { id: String },
    /// The turn ended, finished or not.
    Done,
}

/// A running conversation. Dropping it stops the conversation.
pub struct Voice {
    phase: watch::Receiver<Phase>,
    heard: watch::Receiver<String>,
    #[cfg(test)]
    frames_heard: watch::Receiver<u64>,
    notices: Option<mpsc::UnboundedReceiver<String>>,
    stop: Option<oneshot::Sender<()>>,
    /// Detached on drop, so the conversation hushes and closes the media
    /// host after its stop.
    task: Option<Task<Result<(), VoiceError>>>,
}

impl Voice {
    pub fn phase(&self) -> watch::Receiver<Phase> {
        self.phase.clone()
    }

    /// What the user has said in the turn they are speaking, as transcribed
    /// so far; empty while no turn is open and once it is sent.
    pub fn heard(&self) -> watch::Receiver<String> {
        self.heard.clone()
    }

    #[cfg(test)]
    pub(crate) fn frames_heard(&self) -> watch::Receiver<u64> {
        self.frames_heard.clone()
    }

    /// Stops listening and speaking; a running agent turn carries on.
    pub async fn stop(mut self) -> Result<(), VoiceError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        match self.task.take() {
            Some(task) => task.join().await.unwrap_or(Ok(())),
            None => Ok(()),
        }
    }

    /// What went wrong without ending the conversation, such as a failed
    /// transcription; taken once.
    pub fn notices(&mut self) -> Option<mpsc::UnboundedReceiver<String>> {
        self.notices.take()
    }
}

impl Drop for Voice {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(task) = self.task.take() {
            task.detach();
        }
    }
}

/// Opens the microphone and speaker through `media_host` and starts
/// listening; the speech services are reached over `edge`.
pub async fn start<A>(
    agent: A,
    profile: VoiceProfile,
    media_host: &Path,
    edge: Edge,
) -> Result<Voice, VoiceError>
where
    A: Agent,
{
    let corrections = profile
        .phrases
        .corrections
        .iter()
        .map(|correction| {
            RegexBuilder::new(&correction.pattern)
                .case_insensitive(true)
                .build()
                .map(|pattern| (pattern, correction.replacement.clone()))
                .map_err(|error| VoiceError::Profile(error.to_string()))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let services = Services::new(edge)?;
    let (media, heard) = Media::spawn(media_host).await?;
    converse(
        agent,
        profile,
        corrections,
        services,
        media,
        heard,
        VoiceLog::open(),
    )
    .await
}

async fn converse<A>(
    agent: A,
    profile: VoiceProfile,
    corrections: Vec<(Regex, String)>,
    services: Services,
    media: Media,
    heard: HeardQueue,
    log: VoiceLog,
) -> Result<Voice, VoiceError>
where
    A: Agent,
{
    let media = Arc::new(media);
    media.open(RATE, profile.speech.sample_rate).await?;
    let turn = &profile.turn;
    log.line(format_args!(
        "conversation started: transcription {} at {}, speech {} at {}, pause {}ms, quick pause {}ms, echo guard {}ms",
        profile.transcription.model,
        profile.transcription.url,
        profile.speech.model,
        profile.speech.url,
        turn.pause_millis,
        turn.quick_pause_millis,
        turn.echo_guard_millis
    ));
    let (notices, noticed) = mpsc::unbounded_channel();
    warm(&services, &profile, &notices);
    let (speaker, said) = Speaker::start(
        media.clone(),
        services.clone(),
        profile.speech.clone(),
        log.clone(),
    );
    let (phase_sender, phase) = watch::channel(Phase::Listening);
    let (heard_sender, heard_words) = watch::channel(String::new());
    #[cfg(test)]
    let (frames_heard_sender, frames_heard) = watch::channel(0u64);
    let (stop, stopped) = oneshot::channel();
    let conversation = Conversation {
        agent: Arc::new(agent),
        profile,
        corrections,
        media,
        media_heard: heard,
        said,
        services,
        speaker,
        phase: phase_sender,
        heard: heard_sender,
        #[cfg(test)]
        frames_heard: frames_heard_sender,
        turns: 0,
        live: Live {
            at: Instant::now(),
            len: 0,
            running: None,
            issued: 0,
            shown: 0,
            results: mpsc::channel(4),
        },
        listener: Listener::default(),
        pending_words: None,
        pending_sentence: None,
        held: Vec::new(),
        transcribing: None,
        transcript: None,
        transcripts: mpsc::channel(4),
        turn: None,
        reply: Sentences::default(),
        turn_done: false,
        utterances: RapidHashMap::default(),
        said_order: Vec::new(),
        next_utterance: 0,
        echo_until: Instant::now(),
        note: None,
        approval: None,
        approval_utterance: None,
        asked: false,
        notices,
        log,
        timing: Timing::default(),
    };
    let task = nuclei::spawn(conversation.run(stopped));
    Ok(Voice {
        phase,
        heard: heard_words,
        #[cfg(test)]
        frames_heard,
        notices: Some(noticed),
        stop: Some(stop),
        task: Some(task),
    })
}

/// A local model server loads a model on its first request, seconds the first
/// turn would otherwise wait.
fn warm(services: &Services, profile: &VoiceProfile, notices: &mpsc::UnboundedSender<String>) {
    let (services, transcription, speech) = (
        services.clone(),
        profile.transcription.clone(),
        profile.speech.clone(),
    );
    let language = profile.language.clone();
    let notices = notices.clone();
    nuclei::spawn(async move {
        let silence = vec![0; RATE as usize / 2];
        let (pieces, _) = mpsc::channel(1);
        let (heard, said) = nuclei::join!(
            services.transcribe(&transcription, &language, &silence),
            services.synthesize(&speech, "Okay.", &pieces),
        );
        for error in [heard.err(), said.err()].into_iter().flatten() {
            let _ = notices.send(error.to_string());
        }
    })
    .detach();
}

/// A transcript and the listener's run count it covers.
type Transcribed = (u64, Result<String, VoiceError>);

/// A live transcription's result: the turn it is of, its issue number and
/// what it read.
type Lived = (u64, u64, Result<String, VoiceError>);

/// Transcriptions of the open turn taken while the user speaks, only to show
/// it; whether a turn ends rests on the transcripts taken at its pauses.
struct Live {
    /// When the latest one was taken, and how long the turn's speech was
    /// then: silence after it is no more to read.
    at: Instant,
    len: usize,
    /// The one running, by issue number.
    running: Option<u64>,
    /// The latest issue number, and the latest shown: an older one that
    /// arrives late is dropped, as is any taken before a pause's transcript.
    issued: u64,
    shown: u64,
    results: (mpsc::Sender<Lived>, mpsc::Receiver<Lived>),
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Synthesis {
    Streaming,
    Complete,
    Failed,
}

struct Utterance {
    text: String,
    samples: u64,
    synthesis: Synthesis,
    done: bool,
    reply: bool,
}

/// When the latest turn was sent, and which of its milestones the log has
/// recorded: the reply's first text, its first audio handed to the media
/// host and its first sentence played to the end.
#[derive(Default)]
struct Timing {
    sent: Option<Instant>,
    text: bool,
    audio: bool,
    spoken: bool,
}

impl Timing {
    /// Milliseconds since the turn was sent, once per milestone.
    fn first(&mut self, milestone: fn(&mut Self) -> &mut bool) -> Option<u128> {
        let sent = self.sent?;
        let seen = milestone(self);
        if *seen {
            return None;
        }
        *seen = true;
        Some(sent.elapsed().as_millis())
    }
}

struct Conversation<A> {
    agent: Arc<A>,
    profile: VoiceProfile,
    corrections: Vec<(Regex, String)>,
    media: Arc<Media>,
    media_heard: HeardQueue,
    said: mpsc::UnboundedReceiver<Said>,
    services: Services,
    speaker: Speaker,
    phase: watch::Sender<Phase>,
    heard: watch::Sender<String>,
    #[cfg(test)]
    frames_heard: watch::Sender<u64>,
    /// Counts the turns opened, so a transcript of an earlier one is dropped.
    turns: u64,
    live: Live,
    listener: Listener,
    /// Transcripts are keyed by the listener's run count: one is current
    /// while no voiced run started after its audio was taken.
    transcribing: Option<u64>,
    /// The open turn's latest transcript, by the run count it covers.
    transcript: Option<(u64, String, Ending)>,
    transcripts: (mpsc::Sender<Transcribed>, mpsc::Receiver<Transcribed>),
    turn: Option<Turn>,
    reply: Sentences,
    pending_words: Option<String>,
    pending_sentence: Option<String>,
    /// Sentences of the reply that arrived while the user spoke over it.
    held: Vec<String>,
    turn_done: bool,
    utterances: RapidHashMap<String, Utterance>,
    said_order: Vec<String>,
    next_utterance: u64,
    echo_until: Instant,
    /// The cut-off note the next turn starts with.
    note: Option<String>,
    approval: Option<(String, String)>,
    approval_utterance: Option<String>,
    asked: bool,
    notices: mpsc::UnboundedSender<String>,
    log: VoiceLog,
    timing: Timing,
}

impl<A> Conversation<A>
where
    A: Agent,
{
    async fn run(mut self, mut stopped: oneshot::Receiver<()>) -> Result<(), VoiceError> {
        let outcome = loop {
            nuclei::select! {
                _ = &mut stopped => break Ok(()),
                message = self.media_heard.recv() => match message {
                    Some(Ok(Heard::Frame(samples))) => {
                        self.hear(&samples).await?;
                        #[cfg(test)]
                        self.frames_heard.send_modify(|count| *count += 1);
                    }
                    Some(Ok(Heard::Spoken(utterance))) => self.spoken(&utterance).await?,
                    Some(Err(error)) => break Err(error),
                    None => break Err(VoiceError::Media("The media host stopped.".into())),
                },
                Some(report) = self.said.recv() => self.said(report).await?,
                Some((runs, result)) = self.transcripts.1.recv() => self.transcribed(runs, result).await?,
                Some((turn, issue, result)) = self.live.results.1.recv() => self.lived(turn, issue, result),
                event = next_turn_event(&mut self.turn) => self.turn_event(event).await?,
            }
        };
        let _ = self.speaker.hush(&self.media).await;
        let _ = self.media.close().await;
        outcome
    }

    fn echo_end(&self) -> Instant {
        Instant::now()
            + Duration::from_millis(
                u64::from(self.profile.turn.echo_guard_millis) + OUTPUT_DELAY_MILLIS,
            )
    }

    fn notice(&self, error: impl std::fmt::Display) {
        let error = error.to_string();
        self.log.line(format_args!("notice: {error}"));
        let _ = self.notices.send(error);
    }

    fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    fn any_playing(&self) -> bool {
        self.utterances.values().any(|utterance| !utterance.done)
    }

    fn reply_playing(&self) -> bool {
        self.utterances
            .values()
            .any(|utterance| utterance.reply && !utterance.done)
    }

    fn playback(&self) -> Playback {
        if self.any_playing() || Instant::now() < self.echo_until {
            Playback::Playing
        } else {
            Playback::Silent
        }
    }

    fn turn_full(&self) -> bool {
        self.listener
            .turn()
            .is_some_and(|turn| turn.len() >= MAX_TURN_SAMPLES)
    }

    fn pause(&self, observation: Observation) -> Pause {
        if self.turn_full() || observation.pause_millis >= self.profile.turn.pause_millis {
            Pause::Full
        } else if observation.pause_millis >= self.profile.turn.quick_pause_millis {
            Pause::Quick
        } else {
            Pause::Short
        }
    }

    async fn hear(&mut self, samples: &[i16]) -> Result<(), VoiceError> {
        let observation = self.listener.push(samples);
        let phase = self.phase();
        let listening = !matches!(
            phase,
            Phase::Hearing | Phase::Answering | Phase::Interjecting
        );
        if !listening
            && !self.turn_full()
            && observation.pause_millis < self.profile.turn.quick_pause_millis
        {
            self.transcribe_live();
        }
        if observation.run_millis > 0 {
            if listening && observation.loud {
                let run = if observation.run_millis >= CONFIRM_MILLIS {
                    Run::Confirmed
                } else {
                    Run::Brief
                };
                let playback = self.playback();
                if decide::user_speaks(playback, run) {
                    self.log.line(format_args!(
                        "sound over {phase:?} ({playback:?}) for {}ms: opening a turn",
                        observation.run_millis
                    ));
                    self.listener.open_turn();
                    self.transcript = None;
                    self.transcribing = None;
                    self.turns += 1;
                    self.live.at = Instant::now();
                    self.live.len = 0;
                    self.apply(Event::Speech).await?;
                }
            }
            if listening || !self.turn_full() {
                return Ok(());
            }
        }
        if listening {
            return Ok(());
        }
        let pause = self.pause(observation);
        if pause == Pause::Short {
            return Ok(());
        }
        if self.listener.voiced_millis() < MIN_SPEECH_MILLIS {
            if pause == Pause::Full {
                self.log.line(format_args!(
                    "dropped a turn of {}ms voiced, too short to be speech",
                    self.listener.voiced_millis()
                ));
                self.listener.close_turn();
                self.transcript = None;
                self.transcribing = None;
                self.show(String::new());
                self.apply(Event::Noise).await?;
            }
            return Ok(());
        }
        let runs = self.listener.runs();
        let ending = match &self.transcript {
            Some((transcribed, _, ending)) if *transcribed == runs => *ending,
            _ => Ending::Unknown,
        };
        if ending == Ending::Unknown {
            if self.transcribing != Some(runs) {
                self.transcribe();
            }
            return Ok(());
        }
        if decide::turn_ends(pause, ending) {
            self.end_turn().await?;
        }
        Ok(())
    }

    fn transcribe(&mut self) {
        let Some(turn) = self.listener.turn() else {
            return;
        };
        let audio = speech_span(turn).map(<[i16]>::to_vec);
        let runs = self.listener.runs();
        self.transcribing = Some(runs);
        let services = self.services.clone();
        let service = self.profile.transcription.clone();
        let language = self.profile.language.clone();
        let results = self.transcripts.0.clone();
        nuclei::spawn(async move {
            let result = match audio {
                Some(audio) => services.transcribe(&service, &language, &audio).await,
                None => Ok(String::new()),
            };
            let _ = results.send((runs, result)).await;
        })
        .detach();
    }

    /// Transcribes the open turn so far to show it, once `LIVE_EVERY` passed
    /// since the last time and the user said more, unless a transcription is
    /// already running.
    fn transcribe_live(&mut self) {
        if self.live.running.is_some() || self.transcribing.is_some() {
            return;
        }
        if self.listener.voiced_millis() < MIN_SPEECH_MILLIS
            || Instant::now() < self.live.at + LIVE_EVERY
        {
            return;
        }
        let Some(turn) = self.listener.turn() else {
            return;
        };
        let Some(speech) = speech_span(turn) else {
            return;
        };
        if speech.len() == self.live.len {
            return;
        }
        let audio = speech.to_vec();
        self.live.at = Instant::now();
        self.live.len = audio.len();
        self.live.issued += 1;
        let (turns, issue) = (self.turns, self.live.issued);
        self.live.running = Some(issue);
        let services = self.services.clone();
        let service = self.profile.transcription.clone();
        let language = self.profile.language.clone();
        let results = self.live.results.0.clone();
        nuclei::spawn(async move {
            let result = services.transcribe(&service, &language, &audio).await;
            let _ = results.send((turns, issue, result)).await;
        })
        .detach();
    }

    /// Shows a live transcript unless the turn moved on or a later one shows.
    /// A failed one shows nothing new; the pause's transcription reports.
    fn lived(&mut self, turn: u64, issue: u64, result: Result<String, VoiceError>) {
        if self.live.running == Some(issue) {
            self.live.running = None;
        }
        if turn != self.turns || issue <= self.live.shown || self.listener.turn().is_none() {
            return;
        }
        match result {
            Ok(text) if !text.trim().is_empty() => {
                self.live.shown = issue;
                self.show(text);
            }
            Ok(_) => {}
            Err(error) => tracing::debug!("live transcription: {error}"),
        }
        let hearing = matches!(
            self.phase(),
            Phase::Hearing | Phase::Answering | Phase::Interjecting
        );
        if hearing
            && !self.turn_full()
            && self.listener.observation().pause_millis < self.profile.turn.quick_pause_millis
        {
            self.transcribe_live();
        }
    }

    /// Shows what the user said in the open turn, corrected as it is sent.
    fn show(&self, text: String) {
        let mut text = Some(self.correct(text));
        self.heard.send_if_modified(|shown| match text.take() {
            Some(text) if *shown != text => {
                *shown = text;
                true
            }
            _ => false,
        });
    }

    fn correct(&self, text: String) -> String {
        self.corrections
            .iter()
            .fold(text, |text, (pattern, replacement)| {
                pattern
                    .replace_all(&text, replacement.as_str())
                    .into_owned()
            })
    }

    async fn transcribed(
        &mut self,
        runs: u64,
        result: Result<String, VoiceError>,
    ) -> Result<(), VoiceError> {
        if self.transcribing == Some(runs) {
            self.transcribing = None;
        }
        if runs != self.listener.runs()
            || !matches!(
                self.phase(),
                Phase::Hearing | Phase::Answering | Phase::Interjecting
            )
        {
            return Ok(());
        }
        let text = match result {
            Ok(text) => text,
            Err(error) => {
                self.notice(error);
                String::new()
            }
        };
        let observation = self.listener.observation();
        let pause = self.pause(observation);
        let ending = decide::ending_of(&text);
        let ends = decide::turn_ends(pause, ending);
        self.log.line(format_args!(
            "transcribed {:?} ({}ms voiced) after a {}ms pause: {ending:?}, {}",
            text,
            self.listener.voiced_millis(),
            observation.pause_millis,
            if ends {
                "turn ends"
            } else {
                "waiting for more"
            }
        ));
        // It covers all the turn's speech: no run started since its audio was
        // taken, so no live transcript taken before it says more.
        self.live.shown = self.live.issued;
        if !text.trim().is_empty() {
            self.show(text.clone());
        }
        self.transcript = Some((runs, text, ending));
        if ends {
            self.end_turn().await?;
        }
        Ok(())
    }

    async fn end_turn(&mut self) -> Result<(), VoiceError> {
        let text = self
            .transcript
            .take()
            .map(|(_, text, _)| text)
            .unwrap_or_default();
        let voiced = self.listener.voiced_millis();
        self.listener.close_turn();
        self.transcribing = None;
        self.show(String::new());
        let text = self.correct(text);
        if text.trim().is_empty() {
            return self.apply(Event::Noise).await;
        }
        if sound(&text) {
            self.log.line(format_args!(
                "dropped {text:?} ({voiced}ms voiced): a sound, not speech"
            ));
            return self.apply(Event::Noise).await;
        }
        if phantom(&text) {
            let phase = self.phase();
            let over_the_agent = phase == Phase::Interjecting;
            if over_the_agent || (phase == Phase::Hearing && voiced < PHANTOM_VOICED_MILLIS) {
                self.log.line(format_args!(
                    "dropped {text:?} ({voiced}ms voiced) {}: likely a transcription phantom",
                    if over_the_agent {
                        "said over the agent"
                    } else {
                        "from a short turn"
                    }
                ));
                return self.apply(Event::Noise).await;
            }
        }
        self.pending_words = Some(text);
        self.apply(Event::Words).await
    }

    async fn apply(&mut self, event: Event) -> Result<(), VoiceError> {
        let mut next = Some(event);
        while let Some(event) = next.take() {
            let before = self.phase();
            let transition = decide::step(before, event);
            if transition.phase != before || !transition.actions.is_empty() {
                self.log.line(format_args!(
                    "{before:?} --{event:?}--> {:?} {:?}",
                    transition.phase, transition.actions
                ));
            }
            self.phase.send_replace(transition.phase);
            for action in transition.actions {
                let follows = match action {
                    Action::Pause => self.media.pause().await.map(|()| None)?,
                    Action::Hush => self.hush().await.map(|()| None)?,
                    Action::Interrupt => {
                        self.interrupt();
                        None
                    }
                    Action::Send => self.send().await,
                    Action::Answer => self.answer().await,
                    Action::Say => self.say_reply().await.map(|()| None)?,
                    Action::Ask => self.ask().await.map(|()| None)?,
                    Action::Hold => {
                        self.held.extend(self.pending_sentence.take());
                        None
                    }
                    Action::Release => self.release().await,
                };
                next = next.or(follows);
            }
        }
        Ok(())
    }

    async fn hush(&mut self) -> Result<(), VoiceError> {
        let hushed = self.speaker.hush(&self.media).await?;
        // Drain reports already queued before the hush reply so utterances
        // that finished synthesizing or playing right before hush are recorded.
        while let Ok(report) = self.said.try_recv() {
            self.record_said(report);
        }
        for utterance in self.media_heard.drain_spoken() {
            if let Some(said) = self.utterances.get_mut(&utterance) {
                said.done = true;
            }
        }
        self.log.line(format_args!(
            "hushed {} after {}ms of it played",
            hushed.utterance.as_deref().unwrap_or("nothing"),
            hushed.played_millis
        ));
        let mut heard: Vec<String> = Vec::new();
        for id in &self.said_order {
            let Some(utterance) = self.utterances.get(id) else {
                continue;
            };
            if !utterance.reply || utterance.synthesis != Synthesis::Complete {
                continue;
            }
            if utterance.done {
                heard.push(utterance.text.clone());
            } else if hushed.utterance.as_deref() == Some(id.as_str()) && utterance.samples > 0 {
                let played = u64::from(hushed.played_millis)
                    * u64::from(self.profile.speech.sample_rate)
                    / 1000;
                let words: Vec<&str> = utterance.text.split_whitespace().collect();
                let count = (words.len() as u64 * played.min(utterance.samples) / utterance.samples)
                    as usize;
                if count > 0 {
                    heard.push(format!("{}…", words[..count].join(" ")));
                }
            }
        }
        if self.utterances.values().any(|utterance| utterance.reply) {
            self.note = Some(note::cut_off(&heard));
        }
        self.utterances.clear();
        self.said_order.clear();
        self.approval_utterance = None;
        self.echo_until = self.echo_end();
        Ok(())
    }

    fn interrupt(&mut self) {
        if let Some(turn) = self.turn.take() {
            if self.note.is_none() {
                self.note = Some(note::cut_off(&[]));
            }
            let (agent, notices) = (self.agent.clone(), self.notices.clone());
            nuclei::spawn(async move {
                if let Err(error) = agent.interrupt(turn.id).await {
                    let _ = notices.send(error.to_string());
                }
            })
            .detach();
        }
        self.reply = Sentences::default();
        self.turn_done = false;
        self.held.clear();
        self.approval = None;
        self.approval_utterance = None;
        self.asked = false;
    }

    /// The turn goes on after noise: the paused reply plays on and what it
    /// said meanwhile is said after it, or if no reply audio remains and it
    /// waits on an approval, the approval question is asked.
    async fn release(&mut self) -> Option<Event> {
        if let Err(error) = self.media.resume().await {
            self.notice(error);
        }
        if self.reply_playing() || !self.held.is_empty() {
            return Some(Event::Sentence);
        }
        if self.approval.is_some() {
            if let Some(id) = &self.approval_utterance {
                if self.utterances.get(id).is_some_and(|u| u.samples > 0) {
                    return Some(Event::Question);
                }
                return None;
            }
            return (!self.asked).then_some(Event::Approval);
        }
        (self.turn_done && !self.any_playing()).then(|| {
            self.turn_done = false;
            self.utterances.clear();
            self.said_order.clear();
            Event::Done
        })
    }

    async fn send(&mut self) -> Option<Event> {
        let words = self.pending_words.take().unwrap_or_default();
        let text = match self.note.take() {
            Some(note) => note::opening(&note, &words),
            None => words,
        };
        self.reply = Sentences::default();
        self.turn_done = false;
        self.log.line(format_args!("sent {text:?}"));
        self.timing = Timing {
            sent: Some(Instant::now()),
            ..Timing::default()
        };
        match self.agent.send(text).await {
            Ok(turn) => {
                self.turn = Some(turn);
                None
            }
            Err(error) => {
                self.notice(error);
                Some(Event::Done)
            }
        }
    }

    async fn answer(&mut self) -> Option<Event> {
        let words = self.pending_words.take().unwrap_or_default();
        let phrases = &self.profile.phrases;
        let verdict = decide::understand(&words, &phrases.yes, &phrases.no, &phrases.fillers);
        let (approval, _) = self.approval.clone()?;
        match verdict {
            Answer::Other => Some(Event::Misheard),
            Answer::Yes | Answer::No => {
                match self.agent.decide(approval, verdict == Answer::Yes).await {
                    Ok(()) => {
                        self.approval = None;
                        self.approval_utterance = None;
                        self.asked = false;
                        Some(Event::Understood)
                    }
                    Err(error) => {
                        self.notice(error);
                        Some(Event::Misheard)
                    }
                }
            }
        }
    }

    async fn say_reply(&mut self) -> Result<(), VoiceError> {
        let held = std::mem::take(&mut self.held);
        for text in held.into_iter().chain(self.pending_sentence.take()) {
            self.say(text, true).await?;
        }
        Ok(())
    }

    async fn ask(&mut self) -> Result<(), VoiceError> {
        let Some((_, question)) = &self.approval else {
            return Ok(());
        };
        let say = &self.profile.phrases.say;
        let text = if self.asked {
            say.approval_again.clone()
        } else {
            say.approval.replace("{question}", question)
        };
        self.asked = true;
        let id = self.say(text, false).await?;
        self.approval_utterance = Some(id);
        Ok(())
    }

    async fn say(&mut self, text: String, reply: bool) -> Result<String, VoiceError> {
        self.next_utterance += 1;
        let id = format!("u{}", self.next_utterance);
        self.log.line(format_args!("saying {id}: {text:?}"));
        self.utterances.insert(
            id.clone(),
            Utterance {
                text: text.clone(),
                samples: 0,
                synthesis: Synthesis::Streaming,
                done: false,
                reply,
            },
        );
        self.said_order.push(id.clone());
        self.speaker.say(id.clone(), text).await?;
        Ok(id)
    }

    async fn spoken(&mut self, utterance: &str) -> Result<(), VoiceError> {
        if let Some(said) = self.utterances.get_mut(utterance) {
            said.done = true;
        }
        self.log.line(format_args!("spoken {utterance}"));
        if let Some(millis) = self.timing.first(|timing| &mut timing.spoken) {
            self.log.line(format_args!(
                "first sentence played through {millis}ms after the turn was sent"
            ));
        }
        self.echo_until = self.echo_end();
        self.check_done().await
    }

    fn record_said(&mut self, report: Said) -> Option<String> {
        match report {
            Said::Progress { utterance, samples } => {
                if let Some(said) = self.utterances.get_mut(&utterance) {
                    said.samples = samples;
                }
                if let Some(millis) = self.timing.first(|timing| &mut timing.audio) {
                    self.log.line(format_args!(
                        "first audio reached the speaker {millis}ms after the turn was sent"
                    ));
                }
                Some(utterance)
            }
            Said::Complete { utterance, samples } => {
                if let Some(said) = self.utterances.get_mut(&utterance) {
                    said.samples = samples;
                    said.synthesis = Synthesis::Complete;
                }
                None
            }
            Said::Failed {
                utterance,
                error,
                playing,
            } => {
                self.log.line(format_args!("speech {utterance} failed"));
                self.notice(error);
                if let Some(said) = self.utterances.get_mut(&utterance) {
                    said.synthesis = Synthesis::Failed;
                    if !playing {
                        said.done = true;
                    }
                }
                if self.approval_utterance.as_deref() == Some(utterance.as_str()) {
                    self.approval_utterance = None;
                }
                None
            }
        }
    }

    async fn said(&mut self, report: Said) -> Result<(), VoiceError> {
        let is_failed = matches!(report, Said::Failed { .. });
        let progressed = self.record_said(report);
        if let Some(utterance) = progressed {
            if self.approval_utterance.as_deref() == Some(utterance.as_str())
                && matches!(self.phase(), Phase::Thinking | Phase::Speaking)
            {
                self.apply(Event::Question).await?;
            }
        }
        if is_failed {
            self.check_done().await?;
        }
        Ok(())
    }

    async fn maybe_ask_approval(&mut self) -> Result<(), VoiceError> {
        if self.approval.is_some()
            && !self.asked
            && self.approval_utterance.is_none()
            && !self.reply_playing()
            && matches!(self.phase(), Phase::Thinking | Phase::Speaking)
        {
            self.apply(Event::Approval).await?;
        }
        Ok(())
    }

    async fn turn_event(&mut self, event: Option<TurnEvent>) -> Result<(), VoiceError> {
        match event.unwrap_or(TurnEvent::Done) {
            TurnEvent::Text(delta) => {
                if let Some(millis) = self.timing.first(|timing| &mut timing.text) {
                    self.log.line(format_args!(
                        "first reply text {millis}ms after the turn was sent"
                    ));
                }
                for sentence in self.reply.push(&delta) {
                    self.pending_sentence = Some(sentence);
                    self.apply(Event::Sentence).await?;
                }
            }
            TurnEvent::Approval { id, question } => {
                self.approval = Some((id, question));
                self.approval_utterance = None;
                self.asked = false;
                self.maybe_ask_approval().await?;
            }
            TurnEvent::Settled { id } => {
                if self
                    .approval
                    .as_ref()
                    .is_some_and(|(approval, _)| *approval == id)
                {
                    self.approval = None;
                    self.asked = false;
                    if matches!(self.phase(), Phase::Asking | Phase::Answering) {
                        self.approval_utterance = None;
                        self.apply(Event::Settled).await?;
                    } else if self.approval_utterance.take().is_some() && !self.reply_playing() {
                        self.hush().await?;
                    }
                }
            }
            TurnEvent::Done => {
                if let Some(sent) = self.timing.sent {
                    self.log.line(format_args!(
                        "agent turn done {}ms after it was sent",
                        sent.elapsed().as_millis()
                    ));
                }
                self.finish_turn().await?;
            }
        }
        Ok(())
    }

    async fn finish_turn(&mut self) -> Result<(), VoiceError> {
        {
            if let Some(sentence) = self.reply.finish() {
                self.pending_sentence = Some(sentence);
                self.apply(Event::Sentence).await?;
            }
            self.turn = None;
            self.turn_done = true;
            self.check_done().await?;
        }
        Ok(())
    }

    async fn check_done(&mut self) -> Result<(), VoiceError> {
        self.maybe_ask_approval().await?;
        if self.turn_done
            && !self.any_playing()
            && self.approval.is_none()
            && matches!(self.phase(), Phase::Thinking | Phase::Speaking)
        {
            self.turn_done = false;
            self.utterances.clear();
            self.said_order.clear();
            self.apply(Event::Done).await?;
        }
        Ok(())
    }
}

async fn next_turn_event(turn: &mut Option<Turn>) -> Option<TurnEvent> {
    match turn {
        Some(turn) => turn.events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
