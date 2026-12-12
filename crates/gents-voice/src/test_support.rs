use std::sync::{Arc, Mutex};

use nuclei::sync::mpsc;

use crate::speech::Services;
use crate::{Agent, Turn, TurnEvent, VoiceError};

/// Speech services on the test binary's shared network runtime.
pub(crate) fn services() -> Services {
    Services::new(edge::testing::edge()).unwrap()
}

/// An agent that records what it is sent and answers each turn at once:
/// with `reply`, a turn that stays open; `working`, one that stays open and
/// silent; else an empty finished one. It records each turn's words and the
/// note it opened with apart, the turns it is told to stop and the approvals
/// it is asked to decide.
#[derive(Clone, Default)]
pub(crate) struct Recorder {
    /// Each turn's words, without the note it opened with.
    pub(crate) sent: Arc<Mutex<Vec<String>>>,
    /// The note each turn opened with, if any.
    pub(crate) notes: Arc<Mutex<Vec<Option<String>>>>,
    reply: Option<&'static str>,
    working: bool,
    /// Said before the turn asks the approval, then waits on it.
    asking: Option<(&'static str, &'static str)>,
    pub(crate) interrupted: Arc<Mutex<Vec<String>>>,
    pub(crate) decided: Arc<Mutex<Vec<(String, bool)>>>,
    open: Arc<Mutex<Vec<mpsc::Sender<TurnEvent>>>>,
}

impl Recorder {
    pub(crate) fn replying(reply: &'static str) -> Self {
        Self {
            reply: Some(reply),
            ..Self::default()
        }
    }

    pub(crate) fn working() -> Self {
        Self {
            working: true,
            ..Self::default()
        }
    }

    /// A turn that says `reply`, then waits on the approval `id` and stays
    /// open, as a turn whose tool needs consent does.
    pub(crate) fn asking(reply: &'static str, id: &'static str) -> Self {
        Self {
            asking: Some((reply, id)),
            ..Self::default()
        }
    }
}

impl Agent for Recorder {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        let words = gents_protocol::voice_note::without_note(&text);
        let note = (words.len() < text.len())
            .then(|| text[..text.len() - words.len()].trim_end().to_owned());
        self.notes.lock().unwrap().push(note);
        self.sent.lock().unwrap().push(words.to_owned());
        let (events, received) = mpsc::channel(4);
        match (self.reply, self.asking) {
            (Some(reply), _) => {
                events.send(TurnEvent::Text(reply.into())).await.unwrap();
                self.open.lock().unwrap().push(events);
            }
            (None, Some((reply, id))) => {
                events.send(TurnEvent::Text(reply.into())).await.unwrap();
                events
                    .send(TurnEvent::Approval {
                        id: id.into(),
                        question: "Write notes.txt?".into(),
                    })
                    .await
                    .unwrap();
                self.open.lock().unwrap().push(events);
            }
            (None, None) if self.working => self.open.lock().unwrap().push(events),
            (None, None) => events.send(TurnEvent::Done).await.unwrap(),
        }
        Ok(Turn {
            id: "turn".into(),
            events: received,
        })
    }

    async fn interrupt(&self, turn: String) -> Result<(), VoiceError> {
        self.interrupted.lock().unwrap().push(turn);
        Ok(())
    }

    async fn decide(&self, approval: String, allow: bool) -> Result<(), VoiceError> {
        self.decided.lock().unwrap().push((approval, allow));
        Ok(())
    }
}
