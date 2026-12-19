//! Lean `Runtime.TurnProgress`: the streak of provider turns that only repeat
//! earlier calls, the reminder and the stop it leads to, and the nudge after
//! many calls without a write.

use std::collections::VecDeque;
use std::time::Duration;

use rapidhash::v3::rapidhash_v3;

use crate::compaction::history::is_write_tool;

/// Lean `Runtime.TurnProgress.Print`: one tool call a turn made, as the loop
/// observed it, with the text the call returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Print {
    pub tool: String,
    pub arguments: String,
    pub result: String,
}

/// Lean `Runtime.TurnProgress.noProgressLimit`.
pub(super) const NO_PROGRESS_LIMIT: usize = 3;
/// Lean `Runtime.TurnProgress.stopLimit`.
pub(super) const STOP_LIMIT: usize = 2 * NO_PROGRESS_LIMIT;
/// Lean `Runtime.TurnProgress.seenLimit`.
const SEEN_LIMIT: usize = 512;
/// Lean `Runtime.TurnProgress.waitingMillis`.
const WAITING_MILLIS: u64 = 60_000;
/// Lean `Runtime.TurnProgress.waitingCapMillis`.
const WAITING_CAP_MILLIS: u64 = 1_800_000;
/// Lean `Runtime.TurnProgress.nudgeEvery`.
pub(super) const NUDGE_EVERY: usize = 150;

/// Lean `Runtime.TurnProgress.canonicalText`.
fn canonical_text(text: &str) -> String {
    text.split([' ', '\t', '\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Lean `Runtime.TurnProgress.Print.key`, kept as a digest.
fn key(print: &Print) -> u64 {
    let text = format!(
        "{}\0{}\0{}",
        print.tool,
        canonical_text(&print.arguments),
        canonical_text(&print.result)
    );
    rapidhash_v3(text.as_bytes())
}

/// Lean `Runtime.TurnProgress.Streak`.
#[derive(Default)]
pub(super) struct TurnProgress {
    seen: VecDeque<u64>,
    without: usize,
    waited: u64,
    calls: usize,
    reminded: bool,
    nudged: bool,
}

impl TurnProgress {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Lean `Runtime.TurnProgress.Streak.record`.
    pub(super) fn record(&mut self, calls: Vec<Print>, committed: bool, elapsed: Duration) {
        if committed || calls.iter().any(|call| is_write_tool(&call.tool)) {
            *self = Self::default();
            return;
        }
        let keys: Vec<u64> = calls.iter().map(key).collect();
        let repeating = keys.iter().all(|key| self.seen.contains(key));
        let millis = u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX);
        let waiting = repeating
            && WAITING_MILLIS <= millis
            && self.waited.saturating_add(millis) <= WAITING_CAP_MILLIS;
        let without = if !repeating {
            0
        } else if waiting {
            self.without
        } else {
            self.without + 1
        };
        for key in keys {
            if !self.seen.contains(&key) {
                self.seen.push_back(key);
            }
        }
        while self.seen.len() > SEEN_LIMIT {
            self.seen.pop_front();
        }
        let total = self.calls + calls.len();
        self.reminded = without == NO_PROGRESS_LIMIT && without != self.without;
        self.nudged = self.calls / NUDGE_EVERY < total / NUDGE_EVERY;
        if waiting {
            self.waited += millis;
        }
        self.without = without;
        self.calls = total;
    }

    /// Lean `Runtime.TurnProgress.Streak.stopped`.
    pub(super) fn stopped(&self) -> bool {
        STOP_LIMIT <= self.without
    }

    /// The reminder and the nudge the last turn made due, each given once.
    pub(super) fn take_notices(&mut self) -> (bool, bool) {
        (
            std::mem::take(&mut self.reminded),
            std::mem::take(&mut self.nudged),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(tool: &str, arguments: &str, result: &str) -> Print {
        Print {
            tool: tool.into(),
            arguments: arguments.into(),
            result: result.into(),
        }
    }

    /// The one place the streak's rule meets the loop: every run the family
    /// emits, run through the owner the loop records with.
    #[test]
    fn generated_turn_progress_matches_the_lean_owner() {
        use gents_lean_vocab::families::turn_progress_streak::{self as family, Step, Turn};

        family::replay(|turns: &Vec<Turn>| {
            let mut progress = TurnProgress::new();
            turns
                .iter()
                .map(|turn| {
                    let calls = turn
                        .calls
                        .iter()
                        .map(|print| Print {
                            tool: print.tool.clone(),
                            arguments: print.arguments.clone(),
                            result: print.result.clone(),
                        })
                        .collect();
                    progress.record(
                        calls,
                        turn.committed,
                        Duration::from_millis(turn.millis as u64),
                    );
                    let (reminded, nudged) = (progress.reminded, progress.nudged);
                    Step {
                        without: progress.without as u64,
                        reminded,
                        nudged,
                        stopped: progress.stopped(),
                    }
                })
                .collect()
        });
    }

    #[test]
    fn notices_are_given_once() {
        let mut progress = TurnProgress::new();
        let same = vec![call("read", "{}", "1")];
        for _ in 0..=NO_PROGRESS_LIMIT {
            progress.record(same.clone(), false, Duration::ZERO);
        }
        assert_eq!(progress.take_notices(), (true, false));
        assert_eq!(progress.take_notices(), (false, false));
    }
}
