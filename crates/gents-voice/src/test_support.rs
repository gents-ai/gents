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
/// silent; else an empty finished one. It records the turns it is told to stop.
#[derive(Clone, Default)]
pub(crate) struct Recorder {
    pub(crate) sent: Arc<Mutex<Vec<String>>>,
    reply: Option<&'static str>,
    working: bool,
    pub(crate) interrupted: Arc<Mutex<Vec<String>>>,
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
}

impl Agent for Recorder {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        self.sent.lock().unwrap().push(text);
        let (events, received) = mpsc::channel(4);
        match self.reply {
            Some(reply) => {
                events.send(TurnEvent::Text(reply.into())).await.unwrap();
                self.open.lock().unwrap().push(events);
            }
            None if self.working => self.open.lock().unwrap().push(events),
            None => events.send(TurnEvent::Done).await.unwrap(),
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

    async fn decide(&self, _approval: String, _allow: bool) -> Result<(), VoiceError> {
        Ok(())
    }
}
