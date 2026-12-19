use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use gents_documents::{CompiledScript, VoiceDictionary, VoiceProfile, VoiceScript};
use gents_shell::app::transcript::ChatLine;
use gents_shell::sample::Tone;
use gents_shell::source::VoiceState;
use gents_voice::{Agent, Phase, Turn, TurnEvent, VoiceError};
use nuclei::sync::{mpsc, oneshot};
use rapidhash::{HashMapExt, RapidHashMap, RapidHashSet};

/// What the conversation asks of the source loop, which alone may send and stop turns.
pub(super) enum VoiceCall {
    Send {
        text: String,
        /// The number of followings attached when the conversation asked for this send.
        turns: u64,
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
    pub(super) turns: Turns,
}

/// Numbers the followings a voice conversation attaches, so a spoken send that finishes
/// after a newer typed turn was attached does not replace that typed turn's following.
#[derive(Clone, Default)]
pub(super) struct Turns(Arc<AtomicU64>);

impl Turns {
    pub(super) fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }

    pub(super) fn attach(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Whether a following was attached after the one numbered `at_call` was asked for.
    pub(super) fn superseded(&self, at_call: u64) -> bool {
        self.current() > at_call
    }
}

impl Agent for ShellAgent {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        let (reply, answer) = oneshot::channel();
        self.calls
            .send(VoiceCall::Send {
                text,
                turns: self.turns.current(),
                reply,
            })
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

/// The running conversation, as the source drives it.
pub(crate) trait Conversation: Send {
    fn follow_turn(&self, turn: Turn) -> Result<(), VoiceError>;
    fn stop(self: Box<Self>) -> Pin<Box<dyn Future<Output = Result<(), VoiceError>> + Send>>;
}

impl Conversation for gents_voice::Voice {
    fn follow_turn(&self, turn: Turn) -> Result<(), VoiceError> {
        gents_voice::Voice::follow_turn(self, turn)
    }

    fn stop(self: Box<Self>) -> Pin<Box<dyn Future<Output = Result<(), VoiceError>> + Send>> {
        Box::pin((*self).stop())
    }
}

/// The running conversation and the agent turn it follows.
pub(super) struct Speaking {
    /// Tells this conversation's end from an earlier one's.
    pub(super) id: u64,
    pub(super) tab: u64,
    pub(super) session: Option<String>,
    pub(super) agent: String,
    pub(super) voice: Box<dyn Conversation>,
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
    pub(super) fn new(
        request: String,
        events: mpsc::Sender<TurnEvent>,
        shown: &RapidHashMap<String, ChatLine>,
    ) -> Self {
        Self {
            request,
            events,
            before: shown.keys().cloned().collect(),
            sent: RapidHashMap::new(),
            approval: None,
        }
    }

    /// The following of a new turn replacing `previous`: an approval already passed on
    /// stays known, so an unchanged queued question is not asked again for the new turn.
    pub(super) fn after(
        previous: Option<&Following>,
        request: String,
        events: mpsc::Sender<TurnEvent>,
        shown: &RapidHashMap<String, ChatLine>,
    ) -> Self {
        let mut following = Self::new(request, events, shown);
        following.approval = previous.and_then(|previous| previous.approval.clone());
        following
    }
}

/// What a waiting plugin approval looked like when it was last passed on, so
/// a change in the queue is told once. A different question settles the one
/// the conversation knew before it is asked, so the queued question is never
/// answered by words the user said to the old one.
pub(super) fn approval_changed(
    following: &mut Following,
    waiting: Option<&super::approvals::ApprovalAsk>,
) -> Vec<TurnEvent> {
    match waiting {
        Some(waiting) => {
            if following.approval.as_deref() == Some(waiting.id.as_str()) {
                return Vec::new();
            }
            // A different question settles the one before it is asked: the
            // engine then hushes whatever asked the old one, so the new
            // question is never answered by words said to the old.
            let mut events = Vec::with_capacity(2);
            if let Some(id) = following.approval.take() {
                events.push(TurnEvent::Settled { id });
            }
            following.approval = Some(waiting.id.clone());
            events.push(TurnEvent::Approval {
                id: waiting.id.clone(),
                question: waiting.question.clone(),
            });
            events
        }
        // The question left the queue: settle the one the conversation knows.
        None => following
            .approval
            .take()
            .map(|id| TurnEvent::Settled { id })
            .into_iter()
            .collect(),
    }
}

/// Whether a typed turn sent in `tab` to `agent` in `session` belongs to the
/// conversation, which follows only its own tab and agent and its bound
/// session (or any session before one is bound). A message that steered into the
/// active turn (`steer` with an active request to queue after) joins that turn
/// and is not followed separately; a steer with no active request is a new turn.
pub(super) fn follows(
    speaking: Option<(u64, &str, Option<&str>)>,
    tab: u64,
    agent: &str,
    session: &str,
    steer: bool,
    queued_after: bool,
) -> bool {
    if steer && queued_after {
        return false;
    }
    let Some((my_tab, my_agent, my_session)) = speaking else {
        return false;
    };
    my_tab == tab && my_agent == agent && my_session.is_none_or(|mine| mine == session)
}

/// Passes on what a reply line added since it was last passed on.
pub(super) fn tap(speaking: &mut Option<Speaking>, session: &str, line: &ChatLine) {
    let Some(speaking) = speaking else { return };
    if speaking.session.as_deref() != Some(session) {
        return;
    }
    let Some(following) = &mut speaking.turn else {
        return;
    };
    tap_following(following, line);
}

fn tap_following(following: &mut Following, line: &ChatLine) {
    if line.tone != Tone::Reply {
        return;
    }
    if line.request.as_deref() != Some(following.request.as_str()) {
        return;
    }
    let Some(item) = &line.item else { return };
    if following.before.contains(item) {
        return;
    }
    let sent = following.sent.entry(item.clone()).or_insert(0);
    let Some(added) = line.text.get(*sent..) else {
        return;
    };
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
    let name = if cfg!(windows) {
        "gents-media-host.exe"
    } else {
        "gents-media-host"
    };
    let current = std::env::current_exe().ok()?;
    current
        .ancestors()
        .skip(1)
        .take(2)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// The node's profile for `agent`, else its profile for any agent. A node
/// with none has no words to speak: the voice pack supplies the profile and
/// its dictionaries.
pub(super) fn pick(profiles: Vec<VoiceProfile>, agent: &str) -> Option<VoiceProfile> {
    let mut general = None;
    for profile in profiles {
        match profile.agent_did.as_deref() {
            Some(did) if did == agent => return Some(profile),
            None if general.is_none() => general = Some(profile),
            _ => {}
        }
    }
    general
}

/// The profile's dictionaries in the order it lists them, resolved into one
/// script. A dictionary it names but the node does not have is reported by
/// name, so the fix is a pack install and not a guess.
pub(super) fn script(
    profile: &VoiceProfile,
    dictionaries: Vec<VoiceDictionary>,
) -> Result<CompiledScript, String> {
    let mut by_id: RapidHashMap<&str, VoiceDictionary> = RapidHashMap::new();
    for dictionary in &dictionaries {
        by_id.insert(dictionary.dictionary_id.as_str(), dictionary.clone());
    }
    let mut layered = Vec::with_capacity(profile.dictionary_ids.len());
    let mut missing = Vec::new();
    for id in profile.dictionary_ids.iter().map(|id| id.trim()) {
        match by_id.get(id) {
            Some(dictionary) => layered.push(dictionary.clone()),
            None => missing.push(id),
        }
    }
    if !missing.is_empty() {
        return Err(format!(
            "the node has no voice dictionary {}; install the voice pack that ships it",
            missing
                .iter()
                .map(|id| format!("{id:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if layered.is_empty() {
        return Err("the voice profile names no dictionaries".to_owned());
    }
    VoiceScript::resolve(&layered)
        .and_then(|script| script.compile())
        .map_err(|error| format!("{error:#}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(dictionary_ids: &[&str]) -> VoiceProfile {
        serde_json::from_value(serde_json::json!({
            "voice_profile_id": "desk",
            "node_did": "did:key:n",
            "language": "en",
            "transcription": {"url": "http://h/v1/audio/transcriptions", "model": "m"},
            "speech": {"url": "http://h/v1/audio/speech", "model": "m", "sample_rate": 16_000},
            "dictionary_ids": dictionary_ids,
        }))
        .expect("the fixture is a profile")
    }

    fn dictionary(id: &str, approved: &str) -> VoiceDictionary {
        serde_json::from_value(serde_json::json!({
            "dictionary_id": id,
            "node_did": "did:key:n",
            "say": {
                "approval": "{question} Say yes or no.",
                "approval_again": "Yes or no?",
                "approved": approved,
                "denied": "No.",
                "no_answer": "No answer.",
                "more": "Want the rest?",
                "note_cut_off": "[voice-note] cut off at {heard}",
                "note_cut_off_early": "[voice-note] cut off",
                "note_voice": "[voice-note] spoken",
                "note_glossary": "Names: {terms}."
            },
            "yes": ["yes"],
            "no": ["no"],
            "rest": ["the rest"],
        }))
        .expect("the fixture is a dictionary")
    }

    #[test]
    fn the_profile_lists_the_dictionaries_it_sounds_like() {
        let script = script(
            &profile(&["base", "mine"]),
            vec![dictionary("base", "Okay."), dictionary("mine", "Right.")],
        )
        .expect("both dictionaries are there");
        assert_eq!(script.say().approved, "Right.", "the later dictionary wins");
        assert_eq!(script.say().denied, "No.", "a key only the base sets stays");
    }

    #[test]
    fn a_missing_dictionary_is_named_with_the_pack_that_ships_it() {
        let error = script(
            &profile(&[" base ", "mine", "other"]),
            vec![dictionary("base", "Okay.")],
        )
        .expect_err("two dictionaries are missing");
        assert!(error.contains("\"mine\""), "{error}");
        assert!(error.contains("\"other\""), "{error}");
        assert!(error.contains("voice pack"), "{error}");
    }

    #[test]
    fn a_profile_with_no_dictionaries_is_refused() {
        let error = script(&profile(&[]), Vec::new()).expect_err("nothing to resolve");
        assert!(error.contains("no dictionaries"), "{error}");
    }

    #[test]
    fn a_typed_turn_is_followed_only_for_the_conversations_tab_agent_and_session() {
        let mine = Some((1, "a", Some("s1")));
        assert!(follows(mine, 1, "a", "s1", false, false));
        assert!(!follows(mine, 2, "a", "s1", false, false), "another tab");
        assert!(!follows(mine, 1, "b", "s1", false, false), "another agent");
        assert!(
            !follows(mine, 1, "a", "s2", false, false),
            "another session"
        );
        assert!(
            !follows(mine, 1, "a", "s1", true, true),
            "a message steered into the active turn"
        );
        assert!(
            follows(mine, 1, "a", "s1", true, false),
            "a steer with no active request is a new turn"
        );
        let unbound = Some((1, "a", None));
        assert!(
            follows(unbound, 1, "a", "s9", false, false),
            "binds the tab's session"
        );
        assert!(
            !follows(None, 1, "a", "s1", false, false),
            "voice is not running"
        );
    }

    #[test]
    fn a_reply_line_after_the_snapshot_reaches_the_turn_events() {
        let shown = RapidHashMap::new();
        let (events, mut received) = mpsc::channel(8);
        let mut following = Following::new("request".into(), events, &shown);
        let reply = |text: &str| ChatLine {
            text: text.into(),
            tone: Tone::Reply,
            item: Some("m1".into()),
            change: None,
            under: None,
            tool: None,
            request: Some("request".into()),
        };
        tap_following(&mut following, &reply("Hel"));
        tap_following(&mut following, &reply("Hello"));
        assert!(matches!(received.try_recv(), Ok(TurnEvent::Text(text)) if text == "Hel"));
        assert!(matches!(received.try_recv(), Ok(TurnEvent::Text(text)) if text == "lo"));
    }

    #[test]
    fn a_reply_line_for_another_request_is_not_spoken() {
        let shown = RapidHashMap::new();
        let (events, mut received) = mpsc::channel(8);
        let mut following = Following::new("new".into(), events, &shown);
        let reply = |request: &str| ChatLine {
            text: "text".into(),
            tone: Tone::Reply,
            item: Some("m1".into()),
            change: None,
            under: None,
            tool: None,
            request: Some(request.into()),
        };
        tap_following(&mut following, &reply("old"));
        assert!(
            received.try_recv().is_err(),
            "another request's reply line must not be spoken"
        );
        tap_following(&mut following, &reply("new"));
        assert!(matches!(received.try_recv(), Ok(TurnEvent::Text(text)) if text == "text"));
        let untagged = ChatLine {
            request: None,
            ..reply("new")
        };
        tap_following(&mut following, &untagged);
        assert!(
            received.try_recv().is_err(),
            "a reply line with no request must not be spoken"
        );
    }

    #[test]
    fn replacing_a_following_keeps_an_unchanged_approval_from_being_asked_again() {
        let shown = RapidHashMap::new();
        let (events, _) = mpsc::channel(8);
        let mut first = Following::new("old".into(), events, &shown);
        let waiting = super::super::approvals::ApprovalAsk {
            id: "approval-1".into(),
            question: "Can I write notes.txt?".into(),
        };
        assert_eq!(
            approval_changed(&mut first, Some(&waiting)).len(),
            1,
            "the first following asks the waiting approval"
        );
        let (events, mut received) = mpsc::channel(8);
        let mut second = Following::after(Some(&first), "new".into(), events, &shown);
        assert!(
            approval_changed(&mut second, Some(&waiting)).is_empty(),
            "the new turn must not ask the old turn's approval again"
        );
        assert!(received.try_recv().is_err());
        let next = super::super::approvals::ApprovalAsk {
            id: "approval-2".into(),
            question: "Can I write other.txt?".into(),
        };
        let told = approval_changed(&mut second, Some(&next));
        assert!(
            matches!(
                told.as_slice(),
                [
                    TurnEvent::Settled { id: first },
                    TurnEvent::Approval { id: second, .. }
                ] if first == "approval-1" && second == "approval-2"
            ),
            "a replaced approval settles before the new one is asked"
        );
    }

    #[test]
    fn a_spoken_send_finishing_after_a_typed_turn_attached_does_not_replace_it() {
        let turns = Turns::default();
        let spoken = turns.current();
        assert!(!turns.superseded(spoken), "nothing attached since the send");
        let typed = turns.attach();
        assert!(
            turns.superseded(spoken),
            "a typed following attached after the spoken send supersedes it"
        );
        let spoken_after = turns.current();
        assert!(
            !turns.superseded(spoken_after),
            "a spoken send asked for after the typed turn still installs its following"
        );
        assert!(typed > spoken);
    }
}
