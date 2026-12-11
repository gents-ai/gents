use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use nuclei::sync::{mpsc, watch};

use crate::speech::Services;
use crate::{Agent, Turn, TurnEvent, VoiceError};

/// Speech services on the test binary's shared network runtime.
pub(crate) fn services() -> Services {
    Services::new(edge::testing::edge()).unwrap()
}

/// An agent that records what it is sent and answers each turn at once:
/// with `reply`, a turn that stays open; `working`, one that stays open and
/// silent; `asking`, one that requests an approval and stays open; else an
/// empty finished one. It records each turn's words and the note it opened
/// with apart, the turns it is told to stop and the approvals it is told to
/// decide.
#[derive(Clone)]
pub(crate) struct Recorder {
    /// Each turn's words, without the note it opened with.
    pub(crate) sent: Arc<Mutex<Vec<String>>>,
    sent_watch: watch::Sender<Vec<String>>,
    /// The note each turn opened with, if any.
    pub(crate) notes: Arc<Mutex<Vec<Option<String>>>>,
    reply: Option<&'static str>,
    working: bool,
    approval: Option<(&'static str, &'static str)>,
    fail_decide_once: Arc<AtomicBool>,
    pub(crate) interrupted: Arc<Mutex<Vec<String>>>,
    interrupted_watch: watch::Sender<Vec<String>>,
    pub(crate) decided: Arc<Mutex<Vec<(String, bool)>>>,
    open: Arc<Mutex<Vec<mpsc::Sender<TurnEvent>>>>,
}

impl Default for Recorder {
    fn default() -> Self {
        let (sent_watch, _) = watch::channel(Vec::new());
        let (interrupted_watch, _) = watch::channel(Vec::new());
        Self {
            sent: Arc::default(),
            sent_watch,
            notes: Arc::default(),
            reply: None,
            working: false,
            approval: None,
            fail_decide_once: Arc::default(),
            interrupted: Arc::default(),
            interrupted_watch,
            decided: Arc::default(),
            open: Arc::default(),
        }
    }
}

impl Recorder {
    pub(crate) fn sends(&self) -> watch::Receiver<Vec<String>> {
        self.sent_watch.subscribe()
    }

    pub(crate) fn interrupts(&self) -> watch::Receiver<Vec<String>> {
        self.interrupted_watch.subscribe()
    }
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

    pub(crate) fn replying_then_asking(
        reply: &'static str,
        id: &'static str,
        question: &'static str,
    ) -> Self {
        Self {
            reply: Some(reply),
            approval: Some((id, question)),
            ..Self::default()
        }
    }

    pub(crate) fn asking_failing_once(id: &'static str, question: &'static str) -> Self {
        Self {
            approval: Some((id, question)),
            fail_decide_once: Arc::new(AtomicBool::new(true)),
            ..Self::default()
        }
    }

    pub(crate) async fn settle(&self, id: &str) {
        let sender = self.open.lock().unwrap().last().cloned();
        if let Some(sender) = sender {
            let _ = sender.send(TurnEvent::Settled { id: id.into() }).await;
        }
    }

    pub(crate) async fn finish_turn(&self) {
        let sender = self.open.lock().unwrap().last().cloned();
        if let Some(sender) = sender {
            let _ = sender.send(TurnEvent::Done).await;
        }
    }
}

impl Agent for Recorder {
    async fn send(&self, text: String) -> Result<Turn, VoiceError> {
        let words = gents_protocol::voice_note::without_note(&text);
        let note = (words.len() < text.len())
            .then(|| text[..text.len() - words.len()].trim_end().to_owned());
        self.notes.lock().unwrap().push(note);
        let words = words.to_owned();
        self.sent.lock().unwrap().push(words.clone());
        let mut words = Some(words);
        self.sent_watch
            .send_modify(|turns| turns.extend(words.take()));
        let (events, received) = mpsc::channel(8);
        let mut keep_open = self.working;
        if let Some(reply) = self.reply {
            events.send(TurnEvent::Text(reply.into())).await.unwrap();
            keep_open = true;
        }
        if let Some((id, question)) = self.approval {
            events
                .send(TurnEvent::Approval {
                    id: id.into(),
                    question: question.into(),
                })
                .await
                .unwrap();
            keep_open = true;
        }
        if keep_open {
            self.open.lock().unwrap().push(events);
        } else {
            events.send(TurnEvent::Done).await.unwrap();
        }
        Ok(Turn {
            id: "turn".into(),
            events: received,
        })
    }

    async fn interrupt(&self, turn: String) -> Result<(), VoiceError> {
        self.interrupted.lock().unwrap().push(turn.clone());
        let mut turn = Some(turn);
        self.interrupted_watch
            .send_modify(|turns| turns.extend(turn.take()));
        Ok(())
    }

    async fn decide(&self, approval: String, allow: bool) -> Result<(), VoiceError> {
        self.decided.lock().unwrap().push((approval, allow));
        if self.fail_decide_once.swap(false, Ordering::SeqCst) {
            return Err(VoiceError::Agent("approval submission failed".into()));
        }
        Ok(())
    }
}
