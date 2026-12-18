use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use edge::Edge;
use gents_documents::{CompiledScript, VoiceNumbers, VoiceProfile};
use nuclei::sync::{mpsc, oneshot, watch};
use nuclei::task::Task;
use nuclei::time::Instant;
use rapidhash::RapidHashMap;

use crate::decide::{
    self, Action, Answer, Ask, Ending, Event, Outcome, Pause, Phase, Playback, Run,
};
use crate::listen::{speech_span, Levels, Listener, Observation, RATE};
use crate::log::VoiceLog;
use crate::media::{Heard, HeardQueue, Media};
use crate::sentences::Sentences;
use crate::speaker::{Said, Speaker};
use crate::speech::Services;
use crate::VoiceError;
use gents_protocol::voice_note as note;

/// What a transcript ends like for `decide::turn_ends`: a closed sentence, one
/// that trails off on the pack's own trailing words, or silence.
fn ending_of(text: &str, trailing: &[String]) -> Ending {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        Ending::Closed
    } else if trails_off(trimmed, trailing) {
        Ending::Open
    } else {
        match trimmed.chars().last() {
            Some('.' | '?' | '!') => Ending::Closed,
            _ => Ending::Open,
        }
    }
}

/// Whether `text` stops mid-thought: on a trailing word, an ellipsis, a comma
/// or a dash.
fn trails_off(text: &str, trailing: &[String]) -> bool {
    let text = text.trim_end();
    if text.ends_with("...") || text.ends_with(['\u{2026}', ',', '-', '\u{2014}']) {
        return true;
    }
    decide::words(text)
        .last()
        .is_some_and(|word| trailing.contains(word))
}

/// Whether `text` is nothing but a phrase transcription invents from noise, as
/// the pack lists them.
fn phantom(text: &str, phantoms: &[String]) -> bool {
    let heard = decide::words(text).join(" ");
    phantoms
        .iter()
        .any(|phrase| decide::words(phrase).join(" ") == heard)
}

/// Whether `text` is nothing but sounds: the pack's sound words, repeated or
/// not ("heh heh heh"), or tags transcription writes for them in any language
/// ("[sniff]", "(coughs)", "*sighs*").
fn sound(text: &str, sounds: &[String]) -> bool {
    if sound_tags_only(text) {
        return true;
    }
    let words = decide::words(text);
    let Some(first) = words.first() else {
        return false;
    };
    let is_sound = |heard: &str| {
        sounds
            .iter()
            .any(|phrase| decide::words(phrase).join(" ") == heard)
    };
    is_sound(&words.join(" "))
        || words.len() > 1 && words.iter().all(|word| word == first) && is_sound(first)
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
    follow: mpsc::UnboundedSender<Turn>,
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

    /// Follows a turn that was already submitted for this conversation,
    /// without sending it again.
    pub fn follow_turn(&self, turn: Turn) -> Result<(), VoiceError> {
        self.follow
            .send(turn)
            .map_err(|_| VoiceError::Agent("The conversation ended.".into()))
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
    script: CompiledScript,
    media_host: &Path,
    edge: Edge,
) -> Result<Voice, VoiceError>
where
    A: Agent,
{
    let services = Services::new(edge)?;
    let (media, heard) = Media::spawn(media_host).await?;
    converse(
        agent,
        profile,
        script,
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
    script: CompiledScript,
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
    let reply = Sentences::new(script.clone());
    warm(&services, &profile, &script.say().approved, &notices);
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
    let (follow, adopted) = mpsc::unbounded_channel();
    let levels = Levels {
        voiced: script.numbers().voiced(),
        loud_rms: script.numbers().loud_rms(),
        silent_rms: script.numbers().silent_rms(),
    };
    let conversation = Conversation {
        agent: Arc::new(agent),
        profile,
        script: script.clone(),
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
        listener: Listener::new(levels),
        pending_words: None,
        pending_sentence: None,
        held: Vec::new(),
        adopted,
        transcribing: None,
        transcript: None,
        transcripts: mpsc::channel(4),
        turn: None,
        reply,
        turn_done: false,
        turn_closed: false,
        utterances: RapidHashMap::default(),
        said_order: Vec::new(),
        next_utterance: 0,
        echo_until: Instant::now(),
        note: Some(script.opening_note().to_owned()),
        approval: None,
        prompt_utterance: None,
        asked: false,
        asking: None,
        chunk: 0,
        deferred: Vec::new(),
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
        follow,
        task: Some(task),
    })
}

/// A local model server loads a model on its first request, seconds the first
/// turn would otherwise wait.
fn warm(
    services: &Services,
    profile: &VoiceProfile,
    approved: &str,
    notices: &mpsc::UnboundedSender<String>,
) {
    let approved = approved.to_owned();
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
            services.synthesize(&speech, &approved, &pieces),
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
    script: CompiledScript,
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
    /// The followed turn's sender went away without a Done: it was superseded or
    /// abandoned, and is not finished as a completed turn. The turn stays until a
    /// newer one interrupts it (or the conversation stops).
    turn_closed: bool,
    adopted: mpsc::UnboundedReceiver<Turn>,
    utterances: RapidHashMap<String, Utterance>,
    said_order: Vec<String>,
    next_utterance: u64,
    echo_until: Instant,
    /// The note the next turn opens with: the voice note on the first turn,
    /// then a cut-off note after the user stops a reply.
    note: Option<String>,
    approval: Option<(String, String)>,
    /// The active approval question or rest-offer utterance; the conversation
    /// enters `Asking` only once its audio reaches the speaker (`Event::Question`).
    prompt_utterance: Option<String>,
    asked: bool,
    /// What the last question asked, whose answer the user's next words are.
    asking: Option<Ask>,
    /// Characters of the reply said since the last chunk was offered.
    chunk: u64,
    /// The reply's sentences kept for the rest offer: said only once asked.
    deferred: Vec<String>,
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
            if let Ok(turn) = self.adopted.try_recv() {
                self.follow_turn(turn).await?;
                continue;
            }
            nuclei::select! {
                biased;
                Some(turn) = self.adopted.recv() => self.follow_turn(turn).await?,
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
                event = next_turn_event(&mut self.turn, self.turn_closed) => self.turn_event(event).await?,
            }
        };
        let _ = self.speaker.hush(&self.media).await;
        let _ = self.media.close().await;
        outcome
    }

    async fn follow_turn(&mut self, turn: Turn) -> Result<(), VoiceError> {
        // The typed turn is already sent, so a cut-off note the interrupt makes
        // has no spoken turn to open and is dropped. A note the conversation
        // already held (the opening note, or one restored after a failed send)
        // stays for the next spoken turn.
        let held_note = self.note.is_some();
        self.apply(Event::TypedTurn).await?;
        if !held_note {
            self.note = None;
        }
        self.reply.reset();
        self.pending_words = None;
        self.pending_sentence = None;
        self.held.clear();
        self.turn_done = false;
        self.utterances.clear();
        self.said_order.clear();
        self.approval = None;
        self.prompt_utterance = None;
        self.asked = false;
        self.deferred.clear();
        self.chunk = 0;
        self.asking = None;
        self.timing = Timing::default();
        self.listener.close_turn();
        self.transcript = None;
        self.transcribing = None;
        self.show(String::new());
        self.turn = Some(turn);
        self.turn_closed = false;
        Ok(())
    }

    fn numbers(&self) -> &VoiceNumbers {
        self.script.numbers()
    }

    fn echo_end(&self) -> Instant {
        Instant::now()
            + Duration::from_millis(
                u64::from(self.profile.turn.echo_guard_millis)
                    + self.numbers().output_delay_millis(),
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
        let max_turn_samples =
            (RATE as usize).saturating_mul(self.numbers().max_turn_millis() as usize) / 1000;
        self.listener
            .turn()
            .is_some_and(|turn| turn.len() >= max_turn_samples)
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
                let run = if observation.run_millis >= self.numbers().confirm_millis() {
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
        if self.listener.voiced_millis() < self.numbers().min_speech_millis() {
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
        let audio = speech_span(turn, self.numbers().silent_rms()).map(<[i16]>::to_vec);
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

    /// Transcribes the open turn so far to show it, once the script's
    /// `live_every_millis` passed since the last time and the user said more,
    /// unless a transcription is already running.
    fn transcribe_live(&mut self) {
        if self.live.running.is_some() || self.transcribing.is_some() {
            return;
        }
        let millis = self.numbers().live_every_millis();
        // Zero means the pack asked for no live transcript at all.
        if millis == 0 {
            return;
        }
        let every = Duration::from_millis(millis);
        if self.listener.voiced_millis() < self.numbers().min_speech_millis()
            || Instant::now() < self.live.at + every
        {
            return;
        }
        let Some(turn) = self.listener.turn() else {
            return;
        };
        let silent = self.numbers().silent_rms();
        let Some(audio) = speech_span(turn, silent).map(<[i16]>::to_vec) else {
            return;
        };
        if audio.len() == self.live.len {
            return;
        }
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

    /// Shows what the user said in the open turn, corrected as it is sent. An
    /// answer is shown as it was heard, since a correction never edits one.
    fn show(&self, text: String) {
        let text = if self.asking.is_some() {
            text
        } else {
            self.correct(text)
        };
        let mut text = Some(text);
        self.heard.send_if_modified(|shown| match text.take() {
            Some(text) if *shown != text => {
                *shown = text;
                true
            }
            _ => false,
        });
    }

    fn correct(&self, text: String) -> String {
        self.script
            .corrections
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
        let ending = ending_of(&text, &self.script.script.trailing);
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
        let heard = text.trim().to_owned();
        let voiced = self.listener.voiced_millis();
        self.listener.close_turn();
        self.transcribing = None;
        self.show(String::new());
        // Silence is silence before any correction runs: a correction that
        // matches the empty string would otherwise speak for the user.
        if heard.is_empty() {
            return self.apply(Event::Noise).await;
        }
        // A pack's corrections are for what transcription misheard. They may
        // not answer a question the user was asked, so an answer is read as
        // it was heard.
        let text = if self.phase() == Phase::Answering {
            heard
        } else {
            self.correct(heard)
        };
        if text.trim().is_empty() {
            return self.apply(Event::Noise).await;
        }
        if sound(&text, &self.script.script.sounds) {
            self.log.line(format_args!(
                "dropped {text:?} ({voiced}ms voiced): a sound, not speech"
            ));
            return self.apply(Event::Noise).await;
        }
        let phantoms = &self.script.script.phantoms;
        if phantom(&text, phantoms) {
            let phase = self.phase();
            let over_the_agent = phase == Phase::Interjecting;
            let threshold = self.numbers().phantom_voiced_millis();
            if over_the_agent || (phase == Phase::Hearing && voiced < threshold) {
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
            // A Done only clears the turn where it ends one: reaching it from
            // Asking or Answering is the turn waiting to be settled, not over.
            if event == Event::Done && transition.phase == Phase::Listening {
                self.turn_done = false;
                self.utterances.clear();
                self.said_order.clear();
            }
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
                    Action::Offer => self.offer().await.map(|()| None)?,
                };
                next = next.or(follows);
            }
            // Only a turn's end finishes it: in Asking or Answering the end is
            // still to be taken, so a Done there would clear the flag early and
            // leave the conversation waiting on a turn that is over.
            if next.is_none()
                && self.turn_done
                && self.deferred.is_empty()
                && self.approval.is_none()
                && matches!(self.phase(), Phase::Thinking | Phase::Speaking)
                && !self.any_playing()
            {
                next = Some(Event::Done);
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
        if self.asking.is_none() && self.utterances.values().any(|utterance| utterance.reply) {
            self.note = Some(self.script.say().cut_off(&heard));
        }
        self.utterances.clear();
        self.said_order.clear();
        self.prompt_utterance = None;
        self.echo_until = self.echo_end();
        Ok(())
    }

    fn interrupt(&mut self) {
        self.turn_closed = false;
        if let Some(turn) = self.turn.take() {
            if self.note.is_none() {
                self.note = Some(self.script.say().cut_off(&[]));
            }
            let (agent, notices) = (self.agent.clone(), self.notices.clone());
            nuclei::spawn(async move {
                if let Err(error) = agent.interrupt(turn.id).await {
                    let _ = notices.send(error.to_string());
                }
            })
            .detach();
        }
        self.reply.reset();
        self.turn_done = false;
        self.held.clear();
        self.approval = None;
        self.prompt_utterance = None;
        self.asked = false;
        self.deferred.clear();
        self.chunk = 0;
        self.asking = None;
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
        if let Some(id) = &self.prompt_utterance {
            if self.utterances.get(id).is_some_and(|u| u.samples > 0) {
                return Some(Event::Question);
            }
            return None;
        }
        if self.approval.is_some() {
            return (!self.asked).then_some(Event::Approval);
        }
        if !self.deferred.is_empty() && self.asking.is_none() {
            return Some(Event::Rest);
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
        let note = self.note.take();
        let text = match &note {
            Some(note) => note::opening(note, &words),
            None => words,
        };
        self.reply.reset();
        self.turn_done = false;
        self.log.line(format_args!("sent {text:?}"));
        self.timing = Timing {
            sent: Some(Instant::now()),
            ..Timing::default()
        };
        self.deferred.clear();
        self.chunk = 0;
        match self.agent.send(text).await {
            Ok(turn) => {
                self.turn = Some(turn);
                self.turn_closed = false;
                None
            }
            Err(error) => {
                // The agent never saw the note, so the next turn carries it.
                self.note = note;
                self.notice(error);
                Some(Event::Done)
            }
        }
    }

    /// The user's words answer what was last asked. An approval takes a yes or
    /// no; the rest offer takes a yes as "say the rest" and anything else as a
    /// new turn, which drops the kept rest.
    async fn answer(&mut self) -> Option<Event> {
        let words = self.pending_words.take().unwrap_or_default();
        // The offer or approval this answered may already be gone; then the
        // words are a new turn and the conversation cannot stay in Answering.
        let Some(asked) = self.asking else {
            self.pending_words = Some(words);
            return Some(Event::NewTurn);
        };
        let script = &self.script.script;
        let verdict = decide::asked(
            asked,
            &words,
            &script.yes,
            &script.no,
            &script.fillers,
            &script.rest,
        );
        let outcome = decide::answered(asked, verdict);
        if asked == Ask::Approval && verdict != Answer::Other {
            // The approval may have settled while the answer was being heard;
            // the words are then a new turn, not an answer to nothing.
            let Some((approval, _)) = self.approval.clone() else {
                self.asking = None;
                self.prompt_utterance = None;
                self.pending_words = Some(words);
                return Some(Event::NewTurn);
            };
            if let Err(error) = self.agent.decide(approval, verdict == Answer::Yes).await {
                self.notice(error);
                return Some(Event::Misheard);
            }
            self.approval = None;
            self.prompt_utterance = None;
            self.asked = false;
        }
        match outcome {
            Outcome::Answered if !self.deferred.is_empty() => {
                // An approval asked after the rest did supersedes that offer;
                // answering it offers the kept rest again rather than playing
                // it, which the user never asked for.
                self.asking = None;
                Some(Event::Rest)
            }
            Outcome::Answered => {
                self.asking = None;
                Some(Event::Understood)
            }
            Outcome::Reask => Some(Event::Misheard),
            Outcome::Rest => {
                self.asking = None;
                self.prompt_utterance = None;
                self.held = std::mem::take(&mut self.deferred);
                Some(Event::Resume)
            }
            Outcome::Send => {
                self.asking = None;
                self.prompt_utterance = None;
                self.deferred.clear();
                self.chunk = 0;
                self.pending_words = Some(words);
                Some(Event::NewTurn)
            }
        }
    }

    /// The reply's chunk reached its bound: its rest waits for the user's word.
    async fn offer(&mut self) -> Result<(), VoiceError> {
        self.asking = Some(Ask::Rest);
        self.chunk = 0;
        let more = self.script.say().more.clone();
        let id = self.say(more, false).await?;
        self.prompt_utterance = Some(id);
        Ok(())
    }

    async fn say_reply(&mut self) -> Result<(), VoiceError> {
        let held = std::mem::take(&mut self.held);
        for text in held.into_iter().chain(self.pending_sentence.take()) {
            self.chunk = self.chunk.saturating_add(text.chars().count() as u64);
            self.say(text, true).await.map(drop)?;
        }
        Ok(())
    }

    async fn ask(&mut self) -> Result<(), VoiceError> {
        let say = self.script.say().clone();
        let Some((_, question)) = &self.approval else {
            if self.asking == Some(Ask::Rest) {
                let more = say.more;
                let id = self.say(more, false).await?;
                self.prompt_utterance = Some(id);
                return Ok(());
            }
            return Ok(());
        };
        self.asking = Some(Ask::Approval);
        let text = if self.asked {
            say.approval_again
        } else {
            say.ask(question)
        };
        self.asked = true;
        let id = self.say(text, false).await?;
        self.prompt_utterance = Some(id);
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
                if self.prompt_utterance.as_deref() == Some(utterance.as_str()) {
                    self.prompt_utterance = None;
                }
                None
            }
        }
    }

    async fn said(&mut self, report: Said) -> Result<(), VoiceError> {
        let is_failed = matches!(report, Said::Failed { .. });
        let progressed = self.record_said(report);
        if let Some(utterance) = progressed {
            if self.prompt_utterance.as_deref() == Some(utterance.as_str())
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

    async fn maybe_ask_pending(&mut self) -> Result<(), VoiceError> {
        if self.prompt_utterance.is_some()
            || self.reply_playing()
            || !matches!(self.phase(), Phase::Thinking | Phase::Speaking)
        {
            return Ok(());
        }
        if self.approval.is_some() && !self.asked {
            self.apply(Event::Approval).await?;
        } else if !self.deferred.is_empty() && self.asking.is_none() {
            self.apply(Event::Rest).await?;
        }
        Ok(())
    }

    async fn turn_event(&mut self, event: Option<TurnEvent>) -> Result<(), VoiceError> {
        let Some(event) = event else {
            // The followed turn's sender was dropped without a Done: the shell
            // stopped following it because a newer turn superseded it or the
            // conversation is stopping. Keep the turn waiting for that newer
            // turn to interrupt it, rather than finishing it as a completed
            // turn and skipping the hush and interrupt.
            self.turn_closed = true;
            return Ok(());
        };
        match event {
            TurnEvent::Text(delta) => {
                if let Some(millis) = self.timing.first(|timing| &mut timing.text) {
                    self.log.line(format_args!(
                        "first reply text {millis}ms after the turn was sent"
                    ));
                }
                for sentence in self.reply.push(&delta) {
                    self.next_sentence(sentence).await?;
                }
            }
            TurnEvent::Approval { id, question } => {
                let had_prompt = self.prompt_utterance.take().is_some();
                self.approval = Some((id, question));
                self.asked = false;
                if matches!(self.phase(), Phase::Asking | Phase::Answering) {
                    if self.asking != Some(Ask::Approval) {
                        self.asking = None;
                    }
                    self.apply(Event::Approval).await?;
                } else {
                    if had_prompt && !self.reply_playing() {
                        self.asking = None;
                        self.hush().await?;
                    }
                    self.maybe_ask_pending().await?;
                }
            }
            TurnEvent::Settled { id } => {
                if self
                    .approval
                    .as_ref()
                    .is_some_and(|(approval, _)| *approval == id)
                {
                    self.approval = None;
                    self.asked = false;
                    if self.asking == Some(Ask::Approval) {
                        self.asking = None;
                    }
                    if matches!(self.phase(), Phase::Asking | Phase::Answering) {
                        self.prompt_utterance = None;
                        self.apply(Event::Settled).await?;
                    } else if self.prompt_utterance.take().is_some() && !self.reply_playing() {
                        self.hush().await?;
                    }
                    // A rest offer the approval superseded is offered again,
                    // never played: the user asked for the approval's answer,
                    // not for sentences they have not asked to hear.
                    self.maybe_ask_pending().await?;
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

    /// Says the next sentence, or keeps it for the rest offer once the chunk
    /// reached its bound. The turn then waits for the user's answer even after
    /// it ended.
    async fn next_sentence(&mut self, sentence: String) -> Result<(), VoiceError> {
        if self.asking == Some(Ask::Rest) || !self.deferred.is_empty() {
            self.deferred.push(sentence);
            return Ok(());
        }
        // The rest is offered on the sentence after the bound was reached, and
        // that sentence is kept: offering on the one that reached it would
        // offer what is still if anything at all.
        let bound = u64::from(self.numbers().chunk_chars());
        if self.phase() == Phase::Speaking && decide::rest_pending(self.chunk, bound, true) {
            self.deferred.push(sentence);
            self.maybe_ask_pending().await?;
            return Ok(());
        }
        self.pending_sentence = Some(sentence);
        self.apply(Event::Sentence).await?;
        Ok(())
    }

    async fn finish_turn(&mut self) -> Result<(), VoiceError> {
        if let Some(sentence) = self.reply.finish() {
            self.next_sentence(sentence).await?;
        }
        self.turn = None;
        self.turn_closed = false;
        self.turn_done = true;
        if !self.deferred.is_empty() {
            if self.approval.is_some() {
                self.approval = None;
                self.asked = false;
                if self.asking == Some(Ask::Approval) {
                    self.asking = None;
                    self.prompt_utterance = None;
                }
            }
            self.maybe_ask_pending().await?;
            return Ok(());
        }
        // Nothing was kept: an offer asked nothing, and an approval the
        // finished turn waited on can no longer be answered, so both are
        // settled here and the turn ends once what it said has played.
        if self.asking.is_some() || self.approval.is_some() {
            self.asking = None;
            self.approval = None;
            self.prompt_utterance = None;
            self.asked = false;
        }
        match self.phase() {
            Phase::Asking => self.apply(Event::Done).await?,
            Phase::Answering => self.apply(Event::Settled).await?,
            _ => {}
        }
        self.check_done().await?;
        Ok(())
    }

    /// Ends the turn once it finished and everything it said has played.
    async fn check_done(&mut self) -> Result<(), VoiceError> {
        self.maybe_ask_pending().await?;
        if self.turn_done
            && self.deferred.is_empty()
            && !self.any_playing()
            && self.approval.is_none()
            && matches!(self.phase(), Phase::Thinking | Phase::Speaking)
        {
            self.apply(Event::Done).await?;
        }
        Ok(())
    }
}

async fn next_turn_event(turn: &mut Option<Turn>, closed: bool) -> Option<TurnEvent> {
    if closed {
        return std::future::pending().await;
    }
    match turn {
        Some(turn) => turn.events.recv().await,
        None => std::future::pending().await,
    }
}

#[cfg(test)]
mod tests;
