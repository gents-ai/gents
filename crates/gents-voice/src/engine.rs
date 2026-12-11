use std::future::Future;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use gents_documents::VoiceProfile;
use rapidhash::RapidHashMap;
use regex::{Regex, RegexBuilder};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

use crate::decide::{self, Action, Answer, Ending, Event, Pause, Phase, Playback, Run};
use crate::listen::{speech_span, Listener, RATE};
use crate::media::{Heard, Media};
use crate::sentences::Sentences;
use crate::speaker::{Said, Speaker};
use crate::speech::Services;
use crate::VoiceError;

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
    notices: Option<mpsc::UnboundedReceiver<String>>,
    stop: Option<oneshot::Sender<()>>,
    task: JoinHandle<Result<(), VoiceError>>,
}

impl Voice {
    pub fn phase(&self) -> watch::Receiver<Phase> {
        self.phase.clone()
    }

    /// Stops listening and speaking; a running agent turn carries on.
    pub async fn stop(mut self) -> Result<(), VoiceError> {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        (&mut self.task).await.unwrap_or(Ok(()))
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
    }
}

/// Opens the microphone and speaker through `media_host` and starts
/// listening.
pub async fn start<A>(
    agent: A,
    profile: VoiceProfile,
    media_host: &Path,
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
    let (media, heard) = Media::spawn(media_host).await?;
    converse(agent, profile, corrections, media, heard).await
}

async fn converse<A>(
    agent: A,
    profile: VoiceProfile,
    corrections: Vec<(Regex, String)>,
    media: Media,
    heard: mpsc::Receiver<Result<Heard, VoiceError>>,
) -> Result<Voice, VoiceError>
where
    A: Agent,
{
    let media = Arc::new(media);
    media.open(RATE, profile.speech.sample_rate).await?;
    let services = Services::default();
    let (notices, noticed) = mpsc::unbounded_channel();
    warm(&services, &profile, &notices);
    let (speaker, said) = Speaker::start(media.clone(), services.clone(), profile.speech.clone());
    let (phase_sender, phase) = watch::channel(Phase::Listening);
    let (stop, stopped) = oneshot::channel();
    let conversation = Conversation {
        agent: Arc::new(agent),
        profile,
        corrections,
        media,
        services,
        speaker,
        phase: phase_sender,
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
        asked: false,
        notices,
    };
    let task = tokio::spawn(conversation.run(heard, said, stopped));
    Ok(Voice {
        phase,
        notices: Some(noticed),
        stop: Some(stop),
        task,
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
    tokio::spawn(async move {
        let silence = vec![0; RATE as usize / 2];
        let (pieces, _) = mpsc::channel(1);
        let (heard, said) = tokio::join!(
            services.transcribe(&transcription, &language, &silence),
            services.synthesize(&speech, "Okay.", &pieces),
        );
        for error in [heard.err(), said.err()].into_iter().flatten() {
            let _ = notices.send(error.to_string());
        }
    });
}

/// A transcript and the listener's run count it covers.
type Transcribed = (u64, Result<String, VoiceError>);

struct Utterance {
    text: String,
    samples: u64,
    spoken: bool,
    reply: bool,
}

struct Conversation<A> {
    agent: Arc<A>,
    profile: VoiceProfile,
    corrections: Vec<(Regex, String)>,
    media: Arc<Media>,
    services: Services,
    speaker: Speaker,
    phase: watch::Sender<Phase>,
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
    asked: bool,
    notices: mpsc::UnboundedSender<String>,
}

impl<A> Conversation<A>
where
    A: Agent,
{
    async fn run(
        mut self,
        mut heard: mpsc::Receiver<Result<Heard, VoiceError>>,
        mut said: mpsc::UnboundedReceiver<Said>,
        mut stopped: oneshot::Receiver<()>,
    ) -> Result<(), VoiceError> {
        let outcome = loop {
            tokio::select! {
                _ = &mut stopped => break Ok(()),
                message = heard.recv() => match message {
                    Some(Ok(Heard::Frame(samples))) => self.hear(&samples).await?,
                    Some(Ok(Heard::Spoken(utterance))) => self.spoken(&utterance).await?,
                    Some(Err(error)) => break Err(error),
                    None => break Err(VoiceError::Media("The media host stopped.".into())),
                },
                Some(report) = said.recv() => self.said(report).await?,
                Some((runs, result)) = self.transcripts.1.recv() => self.transcribed(runs, result).await?,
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
        let _ = self.notices.send(error.to_string());
    }

    fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    fn playback(&self) -> Playback {
        let queued = self.utterances.values().any(|utterance| !utterance.spoken);
        if queued || Instant::now() < self.echo_until {
            Playback::Playing
        } else {
            Playback::Silent
        }
    }

    async fn hear(&mut self, samples: &[i16]) -> Result<(), VoiceError> {
        let observation = self.listener.push(samples);
        let phase = self.phase();
        let listening = !matches!(
            phase,
            Phase::Hearing | Phase::Answering | Phase::Interjecting
        );
        if observation.run_millis > 0 {
            if listening && observation.loud {
                let run = if observation.run_millis >= CONFIRM_MILLIS {
                    Run::Confirmed
                } else {
                    Run::Brief
                };
                if decide::user_speaks(self.playback(), run) {
                    self.listener.open_turn();
                    self.transcript = None;
                    self.transcribing = None;
                    self.apply(Event::Speech).await?;
                }
            }
            return Ok(());
        }
        if listening {
            return Ok(());
        }
        let turn_full = self
            .listener
            .turn()
            .is_some_and(|turn| turn.len() >= MAX_TURN_SAMPLES);
        let pause = if turn_full || observation.pause_millis >= self.profile.turn.pause_millis {
            Pause::Full
        } else if observation.pause_millis >= self.profile.turn.quick_pause_millis {
            Pause::Quick
        } else {
            Pause::Short
        };
        if pause == Pause::Short {
            return Ok(());
        }
        if self.listener.voiced_millis() < MIN_SPEECH_MILLIS {
            if pause == Pause::Full {
                self.listener.close_turn();
                self.transcript = None;
                self.transcribing = None;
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
        tokio::spawn(async move {
            let result = match audio {
                Some(audio) => services.transcribe(&service, &language, &audio).await,
                None => Ok(String::new()),
            };
            let _ = results.send((runs, result)).await;
        });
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
        let pause = if observation.pause_millis >= self.profile.turn.pause_millis {
            Pause::Full
        } else if observation.pause_millis >= self.profile.turn.quick_pause_millis {
            Pause::Quick
        } else {
            Pause::Short
        };
        let ending = if text.trim().is_empty() {
            Ending::Closed
        } else {
            Ending::of(&text)
        };
        self.transcript = Some((runs, text, ending));
        if decide::turn_ends(pause, ending) {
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
        self.listener.close_turn();
        self.transcribing = None;
        let text = self
            .corrections
            .iter()
            .fold(text, |text, (pattern, replacement)| {
                pattern
                    .replace_all(&text, replacement.as_str())
                    .into_owned()
            });
        if text.trim().is_empty() {
            return self.apply(Event::Noise).await;
        }
        self.pending_words = Some(text);
        self.apply(Event::Words).await
    }

    async fn apply(&mut self, event: Event) -> Result<(), VoiceError> {
        let mut next = Some(event);
        while let Some(event) = next.take() {
            let transition = decide::step(self.phase(), event);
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
        let mut heard: Vec<String> = Vec::new();
        for id in &self.said_order {
            let Some(utterance) = self.utterances.get(id) else {
                continue;
            };
            if !utterance.reply {
                continue;
            }
            if utterance.spoken {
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
            self.note = Some(if heard.is_empty() {
                "[voice: you were cut off; the user heard none of it]".to_owned()
            } else {
                format!(
                    "[voice: you were cut off; the user heard \"{}\"]",
                    heard.join(" ")
                )
            });
        }
        self.utterances.clear();
        self.said_order.clear();
        self.echo_until = self.echo_end();
        Ok(())
    }

    fn interrupt(&mut self) {
        if let Some(turn) = self.turn.take() {
            if self.note.is_none() {
                self.note = Some("[voice: you were cut off; the user heard none of it]".to_owned());
            }
            let (agent, notices) = (self.agent.clone(), self.notices.clone());
            tokio::spawn(async move {
                if let Err(error) = agent.interrupt(turn.id).await {
                    let _ = notices.send(error.to_string());
                }
            });
        }
        self.reply = Sentences::default();
        self.turn_done = false;
        self.held.clear();
    }

    /// The turn goes on after noise: the paused reply plays on and what it
    /// said meanwhile is said after it, unless it waits on an approval, which
    /// is asked instead.
    async fn release(&mut self) -> Option<Event> {
        if let Err(error) = self.media.resume().await {
            self.notice(error);
        }
        if self.approval.is_some() {
            self.held.clear();
            return Some(Event::Approval);
        }
        let playing = self.utterances.values().any(|utterance| !utterance.spoken);
        if playing || !self.held.is_empty() {
            return Some(Event::Sentence);
        }
        (self.turn_done && !playing).then(|| {
            self.turn_done = false;
            self.utterances.clear();
            self.said_order.clear();
            Event::Done
        })
    }

    async fn send(&mut self) -> Option<Event> {
        let words = self.pending_words.take().unwrap_or_default();
        let text = match self.note.take() {
            Some(note) => format!("{note}\n{words}"),
            None => words,
        };
        self.reply = Sentences::default();
        self.turn_done = false;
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
                if let Err(error) = self.agent.decide(approval, verdict == Answer::Yes).await {
                    self.notice(error);
                }
                self.approval = None;
                self.asked = false;
                Some(Event::Understood)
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
        self.say(text, false).await
    }

    async fn say(&mut self, text: String, reply: bool) -> Result<(), VoiceError> {
        self.next_utterance += 1;
        let id = format!("u{}", self.next_utterance);
        self.utterances.insert(
            id.clone(),
            Utterance {
                text: text.clone(),
                samples: 0,
                spoken: false,
                reply,
            },
        );
        self.said_order.push(id.clone());
        self.speaker.say(id, text).await
    }

    async fn spoken(&mut self, utterance: &str) -> Result<(), VoiceError> {
        if let Some(said) = self.utterances.get_mut(utterance) {
            said.spoken = true;
        }
        self.echo_until = self.echo_end();
        self.check_done().await
    }

    async fn said(&mut self, report: Said) -> Result<(), VoiceError> {
        match report {
            Said::Progress { utterance, samples } => {
                if let Some(said) = self.utterances.get_mut(&utterance) {
                    said.samples = samples;
                }
                Ok(())
            }
            Said::Failed { utterance, error } => {
                self.notice(error);
                if let Some(said) = self.utterances.get_mut(&utterance) {
                    said.spoken = true;
                }
                self.check_done().await
            }
        }
    }

    async fn turn_event(&mut self, event: Option<TurnEvent>) -> Result<(), VoiceError> {
        match event.unwrap_or(TurnEvent::Done) {
            TurnEvent::Text(delta) => {
                for sentence in self.reply.push(&delta) {
                    self.pending_sentence = Some(sentence);
                    self.apply(Event::Sentence).await?;
                }
            }
            TurnEvent::Approval { id, question } => {
                self.approval = Some((id, question));
                self.asked = false;
                self.apply(Event::Approval).await?;
            }
            TurnEvent::Settled { id } => {
                if self
                    .approval
                    .as_ref()
                    .is_some_and(|(approval, _)| *approval == id)
                {
                    self.approval = None;
                    self.asked = false;
                    self.apply(Event::Settled).await?;
                }
            }
            TurnEvent::Done => self.finish_turn().await?,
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
        let playing = self.utterances.values().any(|utterance| !utterance.spoken);
        if self.turn_done && !playing && matches!(self.phase(), Phase::Thinking | Phase::Speaking) {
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
