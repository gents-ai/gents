use std::path::PathBuf;

use gents_documents::{
    VoiceCorrection, VoicePhrases, VoiceProfile, VoiceSay, VoiceSpeech, VoiceTranscription, VoiceTurn,
};
use gents_shell::app::transcript::ChatLine;
use gents_shell::sample::Tone;
use gents_shell::source::VoiceState;
use gents_voice::{Agent, Phase, Turn, TurnEvent, VoiceError};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};
use tokio::sync::{mpsc, oneshot};

/// What the conversation asks of the source loop, which alone may send and stop turns.
pub(super) enum VoiceCall {
    Send {
        text: String,
        reply: oneshot::Sender<Result<Turn, VoiceError>>,
    },
    Interrupt {
        turn: String,
    },
    /// Answers the plugin approval the followed turn waits on.
    Decide {
        approval: String,
        allow: bool,
        reply: oneshot::Sender<Result<(), VoiceError>>,
    },
}

pub(super) struct ShellAgent {
    pub(super) calls: mpsc::UnboundedSender<VoiceCall>,
}

impl Agent for ShellAgent {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(VoiceCall::Send { text, reply })
            .map_err(|_| closed())?;
        answer.await.map_err(|_| closed())?
    }

    async fn interrupt(&self, turn: String) -> Result<(), VoiceError> {
        self.calls
            .send(VoiceCall::Interrupt { turn })
            .map_err(|_| closed())
    }

    async fn decide(&self, approval: String, allow: bool) -> Result<(), VoiceError> {
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(VoiceCall::Decide {
                approval,
                allow,
                reply,
            })
            .map_err(|_| closed())?;
        answer.await.map_err(|_| closed())?
    }
}

fn closed() -> VoiceError {
    VoiceError::Agent("The shell closed.".into())
}

/// The running conversation and the agent turn it follows.
pub(super) struct Speaking {
    /// Tells this conversation's end from an earlier one's.
    pub(super) id: u64,
    pub(super) tab: u64,
    pub(super) session: Option<String>,
    pub(super) agent: String,
    pub(super) voice: gents_voice::Voice,
    pub(super) turn: Option<Following>,
}

/// The reply of one turn as spoken so far: lines shown before it started are not its reply.
pub(super) struct Following {
    pub(super) request: String,
    pub(super) events: mpsc::Sender<TurnEvent>,
    pub(super) before: RapidHashSet<String>,
    pub(super) sent: RapidHashMap<String, usize>,
    /// The waiting plugin approval last passed on, by id.
    pub(super) approval: Option<String>,
}

impl Following {
    pub(super) fn new(request: String, events: mpsc::Sender<TurnEvent>, shown: &RapidHashMap<String, ChatLine>) -> Self {
        Self {
            request,
            events,
            before: shown.keys().cloned().collect(),
            sent: RapidHashMap::new(),
            approval: None,
        }
    }
}

/// What a waiting plugin approval looked like when it was last passed on, so
/// a change in the queue is told once.
pub(super) fn approval_changed(following: &mut Following, waiting: Option<&super::approvals::ApprovalAsk>) -> Option<TurnEvent> {
    let id = waiting.map(|waiting| waiting.id.clone());
    if following.approval == id {
        return None;
    }
    following.approval = id.clone();
    Some(match waiting {
        Some(waiting) => TurnEvent::Approval {
            id: waiting.id.clone(),
            question: waiting.question.clone(),
        },
        None => TurnEvent::Settled { id: id.clone().unwrap_or_default() },
    })
}

/// Passes on what a reply line added since it was last passed on.
pub(super) fn tap(speaking: &mut Option<Speaking>, session: &str, line: &ChatLine) {
    let Some(speaking) = speaking else { return };
    if speaking.session.as_deref() != Some(session) || line.tone != Tone::Reply {
        return;
    }
    let Some(following) = &mut speaking.turn else { return };
    let Some(item) = &line.item else { return };
    if following.before.contains(item) {
        return;
    }
    let sent = following.sent.entry(item.clone()).or_insert(0);
    let Some(added) = line.text.get(*sent..) else { return };
    if added.is_empty() {
        return;
    }
    *sent = line.text.len();
    let _ = following.events.try_send(TurnEvent::Text(added.to_owned()));
}

pub(super) fn state(phase: Phase) -> VoiceState {
    match phase {
        Phase::Listening => VoiceState::Listening,
        Phase::Hearing | Phase::Interjecting => VoiceState::Hearing,
        Phase::Thinking => VoiceState::Thinking,
        Phase::Speaking => VoiceState::Speaking,
        Phase::Asking | Phase::Answering => VoiceState::Asking,
    }
}

/// `gents-media-host` beside this executable, as a build or an install lays them out.
pub(super) fn media_host() -> Option<PathBuf> {
    let name = if cfg!(windows) { "gents-media-host.exe" } else { "gents-media-host" };
    let current = std::env::current_exe().ok()?;
    current
        .ancestors()
        .skip(1)
        .take(2)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The node's profile for `agent`, else its profile for any agent, else local speech services
/// on Ollama's default port.
pub(super) fn pick(profiles: Vec<VoiceProfile>, node: &str, agent: &str) -> VoiceProfile {
    let mut profiles = profiles.into_iter();
    let mut general = None;
    for profile in profiles.by_ref() {
        match profile.agent_did.as_deref() {
            Some(did) if did == agent => return profile,
            None if general.is_none() => general = Some(profile),
            _ => {}
        }
    }
    general.unwrap_or_else(|| local(node))
}

fn local(node: &str) -> VoiceProfile {
    let words = |words: &[&str]| words.iter().map(|word| (*word).to_owned()).collect();
    let corrections = [
        (r"\bde[fv]\s*(?:ra|r|a)?\s*d\.?\s*b\b", "defradb"),
        (r"\bdef\s+i\s*d\s*b\b", "defradb"),
        (r"\bclode\b", "Claude"),
        (r"\bherd(?:er)?(\s+mcp\b)", "herdr$1"),
        (r"\bgens\b", "gents"),
        (r"\b(?:omp|ump)\b", "omp"),
    ];
    VoiceProfile {
        voice_profile_id: "local".into(),
        node_did: node.into(),
        display_name: None,
        description: None,
        agent_did: None,
        language: "en".into(),
        transcription: VoiceTranscription {
            url: "http://127.0.0.1:11434/v1/audio/transcriptions".into(),
            model: "lfm3-audio".into(),
            prompt: None,
        },
        speech: VoiceSpeech {
            url: "http://127.0.0.1:11434/v1/audio/speech".into(),
            model: "phonon:40m-en".into(),
            voice: Some("Harper".into()),
            sample_rate: 24_000,
        },
        turn: VoiceTurn::default(),
        phrases: VoicePhrases {
            say: VoiceSay {
                approval: "{question} Say yes or no.".into(),
                approval_again: "Sorry, was that a yes or a no?".into(),
                approved: "Okay.".into(),
                denied: "Okay, I won't.".into(),
                no_answer: "Sorry, I didn't get an answer to that.".into(),
                more: "That was a lot. Want the rest?".into(),
            },
            read: Default::default(),
            yes: words(&[
                "yes", "yeah", "yep", "yup", "sure", "go ahead", "do it", "run it", "allow it", "allow",
                "approve", "approved", "confirm", "confirmed", "that's right", "correct", "sounds good",
                "fine", "more", "continue", "keep going", "go on", "read it", "finish it",
            ]),
            no: words(&[
                "no", "nope", "don't", "do not", "not", "wait", "stop", "cancel", "never", "hold on", "nah",
                "deny",
            ]),
            fillers: words(&[
                "okay", "ok", "please", "and", "um", "uh", "oh", "go", "it", "now", "thanks", "thank you",
                "that's", "the", "rest", "on", "read", "keep", "continue", "finish", "more",
            ]),
            corrections: corrections
                .iter()
                .map(|(pattern, replacement)| VoiceCorrection {
                    pattern: (*pattern).into(),
                    replacement: (*replacement).into(),
                })
                .collect(),
        },
        created_at: None,
        tags: Vec::new(),
    }
}
