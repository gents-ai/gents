//! The running strip as drawn: the rows the source tells, with finished workers folded into one.

use super::transcript::Tab;
use crate::sample::{Opens, RunState, Running};
use rapidhash::RapidHashSet;

/// A row of the strip as drawn, top to bottom.
pub(crate) enum StripRow<'a> {
    Running(&'a Running),
    /// The folded workers, in told order: done ones and settled failures.
    Finished(Vec<&'a Running>),
}

/// What a strip row is, held across updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StripKey {
    Running(Opens),
    Finished,
}

impl StripRow<'_> {
    pub(crate) fn key(&self) -> StripKey {
        match self {
            StripRow::Running(row) => StripKey::Running(row.opens.clone()),
            StripRow::Finished(_) => StripKey::Finished,
        }
    }

    /// Whether this row shows what `key` named: its own row, or a worker folded into it.
    fn holds(&self, key: &StripKey) -> bool {
        match (self, key) {
            (StripRow::Running(row), StripKey::Running(opens)) => row.opens == *opens,
            (StripRow::Finished(_), StripKey::Finished) => true,
            (StripRow::Finished(rows), StripKey::Running(opens)) => {
                rows.iter().any(|row| row.opens == *opens)
            }
            (StripRow::Running(_), StripKey::Finished) => false,
        }
    }
}

impl Tab {
    /// The told rows with the folded ones taken out, then one Finished row when any folded.
    pub(crate) fn strip(&self) -> Vec<StripRow<'_>> {
        let (folded, shown): (Vec<_>, Vec<_>) = self
            .running
            .iter()
            .partition(|row| folds(row, &self.settled));
        let mut strip: Vec<_> = shown.into_iter().map(StripRow::Running).collect();
        if !folded.is_empty() {
            strip.push(StripRow::Finished(folded));
        }
        strip
    }

    pub(crate) fn strip_len(&self) -> usize {
        self.strip().len()
    }

    pub(crate) fn selected_row(&self) -> Option<StripRow<'_>> {
        self.running_sel
            .and_then(|row| self.strip().into_iter().nth(row))
    }

    /// After the rows or `settled` changed: `key`'s row stays selected; a row that folded hands
    /// the selection to the Finished row; otherwise the old index is kept in range; with no rows,
    /// nothing is selected.
    pub(crate) fn reselect(&mut self, key: Option<StripKey>) {
        let strip = self.strip();
        let kept = key.and_then(|key| strip.iter().position(|row| row.holds(&key)));
        let last = strip.len().checked_sub(1);
        let clamped = self.running_sel.zip(last).map(|(sel, last)| sel.min(last));
        self.running_sel = kept.or(clamped);
    }
}

/// A done subagent, or a failed one in `settled`. Jobs never fold.
fn folds(row: &Running, settled: &RapidHashSet<String>) -> bool {
    match (&row.opens, row.state) {
        (Opens::Agent(_), RunState::Done) => true,
        (Opens::Agent(session), RunState::Failed) => settled.contains(session),
        _ => false,
    }
}
