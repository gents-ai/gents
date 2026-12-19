use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use nuclei::time::Instant;

use crate::commands::cloud::{DevicePolls, PollStep};
use crate::commands::eval::init::turn::Turn as EvalTurn;
use crate::commands::shell::voice::Conversation;
use gents_voice::{Turn, TurnEvent, VoiceError};

pub(crate) struct ScriptedPolls {
    steps: Mutex<VecDeque<PollStep>>,
    asked_at: Mutex<Vec<Duration>>,
    started: Instant,
}

impl ScriptedPolls {
    pub(crate) fn new(steps: impl IntoIterator<Item = PollStep>) -> Self {
        Self {
            steps: Mutex::new(steps.into_iter().collect()),
            asked_at: Mutex::new(Vec::new()),
            started: Instant::now(),
        }
    }

    pub(crate) fn asked_at_secs(&self) -> Vec<u64> {
        self.asked_at
            .lock()
            .expect("poll times")
            .iter()
            .map(Duration::as_secs)
            .collect()
    }
}

impl DevicePolls for ScriptedPolls {
    async fn poll_once(&self, _device_code: &str) -> Result<PollStep> {
        self.asked_at
            .lock()
            .expect("poll times")
            .push(self.started.elapsed());
        Ok(self
            .steps
            .lock()
            .expect("script")
            .pop_front()
            .unwrap_or(PollStep::Pending))
    }
}

pub(crate) struct ScriptedTurn {
    replies: VecDeque<String>,
    pub(crate) sent: Vec<String>,
}

impl ScriptedTurn {
    pub(crate) fn new<S>(replies: impl IntoIterator<Item = S>) -> Self
    where
        S: Into<String>,
    {
        Self {
            replies: replies.into_iter().map(Into::into).collect(),
            sent: Vec::new(),
        }
    }
}

#[async_trait::async_trait]
impl EvalTurn for ScriptedTurn {
    async fn send(&mut self, content: &str) -> Result<String> {
        self.sent.push(content.to_owned());
        self.replies
            .pop_front()
            .context("the scripted author has no reply left")
    }

    fn session_id(&self) -> &str {
        "scripted-session"
    }

    fn shows_replies(&self) -> bool {
        false
    }
}

/// A voice conversation that keeps the turns it is handed, and records whether
/// the turn followed before each new one had already closed when it arrived.
#[derive(Clone, Default)]
pub(crate) struct RecordingConversation {
    closed_before_next: Arc<Mutex<Vec<String>>>,
    turns: Arc<Mutex<Vec<Turn>>>,
}

impl RecordingConversation {
    pub(crate) fn new() -> Self {
        Self::default()
    }

    /// The requests of the turns handed over, draining any events already sent.
    pub(crate) fn followed(&self) -> Vec<String> {
        let mut turns = self.turns.lock().unwrap();
        let ids = turns.iter().map(|turn| turn.id.clone()).collect();
        for turn in turns.iter_mut() {
            while turn.events.try_recv().is_ok() {}
        }
        ids
    }

    /// Drains the events already sent for the last handed-over turn.
    pub(crate) fn drain_last(&self) -> Vec<TurnEvent> {
        let mut turns = self.turns.lock().unwrap();
        let mut events = Vec::new();
        if let Some(turn) = turns.last_mut() {
            while let Ok(event) = turn.events.try_recv() {
                events.push(event);
            }
        }
        events
    }

    /// Turns whose predecessor's sender had already closed when they arrived.
    pub(crate) fn closed_before_next(&self) -> Vec<String> {
        self.closed_before_next.lock().unwrap().clone()
    }
}

impl Conversation for RecordingConversation {
    fn follow_turn(&self, turn: Turn) -> Result<(), VoiceError> {
        let mut turns = self.turns.lock().unwrap();
        if let Some(previous) = turns.last_mut() {
            while previous.events.try_recv().is_ok() {}
            if matches!(
                previous.events.try_recv(),
                Err(nuclei::sync::mpsc::error::TryRecvError::Disconnected)
            ) {
                self.closed_before_next
                    .lock()
                    .unwrap()
                    .push(turn.id.clone());
            }
        }
        turns.push(turn);
        Ok(())
    }

    fn stop(
        self: Box<Self>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), VoiceError>> + Send>> {
        Box::pin(async { Ok(()) })
    }
}
