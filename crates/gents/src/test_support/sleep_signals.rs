//! A system that announces sleep when a test says so and records the delay
//! locks it hands out.

use std::time::Duration;

use nuclei::sync::mpsc;

use crate::runtime::sleep_handover::{SleepSignalError, SleepSignals};

/// What the system saw, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum SleepEvent {
    Locked,
    Refused,
    Released,
}

/// The test's end: announce sleep and waking, end the announcements.
pub(crate) struct SleepAnnouncer {
    announce: mpsc::UnboundedSender<bool>,
    events: mpsc::UnboundedReceiver<SleepEvent>,
}

impl SleepAnnouncer {
    pub(crate) fn suspend(&self) {
        let _ = self.announce.send(true);
    }

    pub(crate) fn wake(&self) {
        let _ = self.announce.send(false);
    }

    /// End the announcements, as a system that stops announcing does.
    pub(crate) fn end(self) -> mpsc::UnboundedReceiver<SleepEvent> {
        self.events
    }

    /// What the system saw and the test did not read yet, without waiting.
    pub(crate) fn seen(&mut self) -> Option<SleepEvent> {
        self.events.try_recv().ok()
    }

    /// The next thing the system saw; `None` once the watcher dropped it.
    pub(crate) async fn event(&mut self) -> Option<SleepEvent> {
        self.events.recv().await
    }
}

pub(crate) struct ScriptedSleep {
    announcements: mpsc::UnboundedReceiver<bool>,
    events: mpsc::UnboundedSender<SleepEvent>,
    refusals: usize,
    allowance: Duration,
}

/// A system that waits `allowance` for a held lock and refuses the first
/// `refusals` locks asked for.
pub(crate) fn scripted_sleep(
    allowance: Duration,
    refusals: usize,
) -> (ScriptedSleep, SleepAnnouncer) {
    let (announce, announcements) = mpsc::unbounded_channel();
    let (events, seen) = mpsc::unbounded_channel();
    (
        ScriptedSleep {
            announcements,
            events,
            refusals,
            allowance,
        },
        SleepAnnouncer {
            announce,
            events: seen,
        },
    )
}

pub(crate) struct ScriptedLock(mpsc::UnboundedSender<SleepEvent>);

impl Drop for ScriptedLock {
    fn drop(&mut self) {
        let _ = self.0.send(SleepEvent::Released);
    }
}

impl SleepSignals for ScriptedSleep {
    type Lock = ScriptedLock;

    async fn inhibit(&mut self) -> Result<ScriptedLock, SleepSignalError> {
        if self.refusals > 0 {
            self.refusals -= 1;
            let _ = self.events.send(SleepEvent::Refused);
            return Err(SleepSignalError::Inhibit("scripted refusal".to_owned()));
        }
        let _ = self.events.send(SleepEvent::Locked);
        Ok(ScriptedLock(self.events.clone()))
    }

    async fn next(&mut self) -> Option<bool> {
        self.announcements.recv().await
    }

    fn allowance(&self) -> Duration {
        self.allowance
    }
}
