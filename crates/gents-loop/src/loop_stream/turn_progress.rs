//! Lean `Runtime.TurnProgress`: the streak of provider turns that made no
//! progress, and the limit after which the loop ends the request as
//! `noProgress` instead of paying for more of the same turns.

/// Lean `Runtime.TurnProgress.Print`: one tool call a turn made, as the loop
/// observed it, with the text the call returned.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Print {
    pub tool: String,
    pub arguments: String,
    pub result: String,
}

/// Lean `Runtime.TurnProgress.progressed`: committing to the request's state,
/// staging the tools it uses, or calling something the previous turn did not
/// call is progress. A call repeats only when its tool, its arguments and its
/// result all match, so re-reading a source whose content changed is progress;
/// a turn's prose never is.
pub(super) fn progressed(previous: &[Print], calls: &[Print], committed: bool) -> bool {
    committed || calls.iter().any(|call| !previous.contains(call))
}

/// Lean `Runtime.TurnProgress.noProgressLimit`, fixed by the model.
pub(super) const NO_PROGRESS_LIMIT: usize = 3;

/// Lean `Runtime.TurnProgress.Streak`: the prints of the turn just finished and
/// how many turns in a row made no progress.
#[derive(Default)]
pub(super) struct TurnProgress {
    previous: Vec<Print>,
    without: usize,
}

impl TurnProgress {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Lean `Runtime.TurnProgress.Streak.record`: a turn that made progress
    /// clears the streak, so only an unbroken run of turns can end the request.
    pub(super) fn record(&mut self, calls: Vec<Print>, committed: bool) {
        let progressed = progressed(&self.previous, &calls, committed);
        self.previous = calls;
        self.without = if progressed { 0 } else { self.without + 1 };
    }

    /// Lean `Runtime.TurnProgress.Streak.stopped`.
    pub(super) fn stopped(&self) -> bool {
        NO_PROGRESS_LIMIT <= self.without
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

    /// The one place the streak's rule meets the loop: every turn the family
    /// emits, run through the owner the loop records with.
    #[test]
    fn generated_turn_progress_matches_the_lean_owner() {
        use gents_lean_vocab::families::turn_progress_streak::{
            self as family, Print as WirePrint,
        };

        let observe = |prints: &[WirePrint]| {
            prints
                .iter()
                .map(|print| Print {
                    tool: print.tool.clone(),
                    arguments: print.arguments.clone(),
                    result: print.result.clone(),
                })
                .collect::<Vec<_>>()
        };
        family::replay(|turn: &family::Turn| {
            progressed(
                &observe(&turn.previous),
                &observe(&turn.calls),
                turn.committed,
            )
        });
    }

    #[test]
    fn a_turn_without_progress_advances_the_streak_by_exactly_one() {
        let mut progress = TurnProgress::new();
        let same = vec![call("read", "{\"path\":\"a\"}", "1")];
        // The start has no previous prints, so a first call is new by
        // construction; only the turns after it can be a repeat.
        progress.record(same.clone(), false);
        assert!(!progress.stopped());
        for _ in 0..NO_PROGRESS_LIMIT - 1 {
            progress.record(same.clone(), false);
            assert!(!progress.stopped());
        }
        progress.record(same, false);
        assert!(progress.stopped());
    }

    #[test]
    fn a_turn_that_committed_or_called_something_new_clears_the_streak() {
        let mut progress = TurnProgress::new();
        let same = vec![call("read", "{\"path\":\"a\"}", "1")];
        for _ in 0..NO_PROGRESS_LIMIT {
            progress.record(same.clone(), false);
        }
        progress.record(same.clone(), true);
        assert!(!progress.stopped());
        progress.record(same.clone(), false);
        progress.record(same.clone(), false);
        assert!(!progress.stopped());
        progress.record(vec![call("read", "{\"path\":\"b\"}", "1")], false);
        assert!(!progress.stopped());
    }

    /// Polling a job that is advancing is not re-reading a still one: the same
    /// call returning a different result is progress.
    #[test]
    fn a_repeated_call_whose_result_changed_clears_the_streak() {
        let mut progress = TurnProgress::new();
        for index in 0..=NO_PROGRESS_LIMIT {
            progress.record(
                vec![call("poll", "{\"job\":\"a\"}", &index.to_string())],
                false,
            );
        }
        assert!(!progress.stopped());
    }
}
