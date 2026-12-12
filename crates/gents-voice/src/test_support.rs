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
/// silent; `asking`, one that requests an approval and stays open; else an
/// empty finished one. It records the turns it is told to stop and the
/// approvals it is told to decide.
#[derive(Clone, Default)]
pub(crate) struct Recorder {
    pub(crate) sent: Arc<Mutex<Vec<String>>>,
    reply: Option<&'static str>,
    working: bool,
    approval: Option<(&'static str, &'static str)>,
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

    pub(crate) fn asking(id: &'static str, question: &'static str) -> Self {
        Self {
            approval: Some((id, question)),
            ..Self::default()
        }
    }
}

impl Agent for Recorder {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        self.sent.lock().unwrap().push(text);
        let (events, received) = mpsc::channel(4);
        match (self.reply, self.approval) {
            (Some(reply), _) => {
                events.send(TurnEvent::Text(reply.into())).await.unwrap();
                self.open.lock().unwrap().push(events);
            }
            (None, Some((id, question))) => {
                events
                    .send(TurnEvent::Approval {
                        id: id.into(),
                        question: question.into(),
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
