use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Minimum committed unindexed messages before a live active session flushes a
/// chunk mid-request (a tail that fills one chunk also triggers
/// `Backlog::BatchReady`).
pub const LIVE_BATCH_MIN_MESSAGES: usize = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Backlog {
    Empty,
    UnderBatch,
    BatchReady,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestActivity {
    Active,
    Quiet,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerKind {
    Background,
    ExplicitReindex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TailOwnership {
    Native,
    ExternalImportOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IndexDecision {
    Skip,
    Defer,
    Flush,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WatermarkCheck {
    MatchesSnapshot,
    AlreadyCovered,
    AdvancedPartially,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CommitDecision {
    CommitChunks,
    DropCovered,
    RetryFromFreshWatermark,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CutCheck {
    Current,
    Stale,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionContents {
    Native,
    HoldsImport,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RebuildDecision {
    Keep,
    Defer,
    Rebuild,
}

/// Owner of `SessionSearchIndex.decideRebuild` (`Proofs/Session/SearchIndex.lean`).
pub fn decide_rebuild(
    cut: CutCheck,
    activity: RequestActivity,
    trigger: TriggerKind,
    contents: SessionContents,
) -> RebuildDecision {
    match (cut, trigger, contents, activity) {
        (CutCheck::Current, _, _, _) => RebuildDecision::Keep,
        (CutCheck::Stale, TriggerKind::ExplicitReindex, _, _) => RebuildDecision::Rebuild,
        (CutCheck::Stale, TriggerKind::Background, SessionContents::HoldsImport, _) => {
            RebuildDecision::Keep
        }
        (CutCheck::Stale, TriggerKind::Background, SessionContents::Native, activity) => {
            match activity {
                RequestActivity::Active => RebuildDecision::Defer,
                RequestActivity::Quiet => RebuildDecision::Rebuild,
            }
        }
    }
}

/// Owner of `SessionSearchIndex.decideIndex` (`Proofs/Session/SearchIndex.lean`).
pub fn decide_index(
    backlog: Backlog,
    activity: RequestActivity,
    trigger: TriggerKind,
    ownership: TailOwnership,
) -> IndexDecision {
    match backlog {
        Backlog::Empty => IndexDecision::Skip,
        Backlog::UnderBatch => match (ownership, trigger) {
            (TailOwnership::ExternalImportOnly, TriggerKind::Background) => IndexDecision::Skip,
            (_, TriggerKind::ExplicitReindex) => IndexDecision::Flush,
            (TailOwnership::Native, TriggerKind::Background) => match activity {
                RequestActivity::Active => IndexDecision::Defer,
                RequestActivity::Quiet => IndexDecision::Flush,
            },
        },
        Backlog::BatchReady => match (ownership, trigger) {
            (TailOwnership::ExternalImportOnly, TriggerKind::Background) => IndexDecision::Skip,
            (_, _) => IndexDecision::Flush,
        },
    }
}

/// Owner of `SessionSearchIndex.decideCommit` (`Proofs/Session/SearchIndex.lean`).
pub fn decide_commit(check: WatermarkCheck, cut: CutCheck) -> CommitDecision {
    match (check, cut) {
        (WatermarkCheck::MatchesSnapshot, _) => CommitDecision::CommitChunks,
        (WatermarkCheck::AlreadyCovered, CutCheck::Current) => CommitDecision::DropCovered,
        _ => CommitDecision::RetryFromFreshWatermark,
    }
}

/// Owner of `SessionSearchIndex.importOwnsIndex` (`Proofs/Session/SearchIndex.lean`).
pub(crate) fn import_owns_index(
    messages: TailOwnership,
    source_covers_index: bool,
    last_import_failed: bool,
) -> bool {
    messages == TailOwnership::ExternalImportOnly && (source_covers_index || last_import_failed)
}

/// Owner of `SessionSearchIndex.classifyWatermark` (`Proofs/Session/SearchIndex.lean`).
pub fn classify_watermark(
    snapshot_watermark: u64,
    current_watermark: u64,
    target_end_seq: u64,
) -> WatermarkCheck {
    if current_watermark == snapshot_watermark {
        WatermarkCheck::MatchesSnapshot
    } else if current_watermark >= target_end_seq {
        WatermarkCheck::AlreadyCovered
    } else {
        WatermarkCheck::AdvancedPartially
    }
}

pub fn classify_backlog(
    pending_messages: usize,
    pending_chars: usize,
    chunk_chars: usize,
) -> Backlog {
    if pending_messages == 0 {
        Backlog::Empty
    } else if pending_messages >= LIVE_BATCH_MIN_MESSAGES || pending_chars >= chunk_chars {
        Backlog::BatchReady
    } else {
        Backlog::UnderBatch
    }
}

/// Quiet window since a full sweep finished before an owed access sweep runs.
pub const SWEEP_QUIET_WINDOW: Duration = Duration::from_secs(5 * 60);

/// Safety window after which a tick runs a full sweep with nothing owed.
pub const SWEEP_SAFETY_WINDOW: Duration = Duration::from_secs(60 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepCause {
    Startup,
    Overflow,
    FeedClosed,
    AccessChanged,
    SettingsChanged,
    Tick,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepOwed {
    Settled,
    AccessOwed,
    RetryOwed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepAge {
    Fresh,
    PastQuiet,
    PastSafety,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SweepDecision {
    RunFull,
    Wait,
}

/// Owner of `SessionSearchIndex.decideSweep` (`Proofs/Session/SearchIndex.lean`).
pub fn decide_sweep(cause: SweepCause, owed: SweepOwed, age: SweepAge) -> SweepDecision {
    match cause {
        SweepCause::Startup
        | SweepCause::Overflow
        | SweepCause::FeedClosed
        | SweepCause::SettingsChanged => SweepDecision::RunFull,
        SweepCause::AccessChanged => SweepDecision::Wait,
        SweepCause::Tick => match owed {
            SweepOwed::RetryOwed => SweepDecision::RunFull,
            SweepOwed::AccessOwed => match age {
                SweepAge::Fresh => SweepDecision::Wait,
                SweepAge::PastQuiet | SweepAge::PastSafety => SweepDecision::RunFull,
            },
            SweepOwed::Settled => match age {
                SweepAge::Fresh | SweepAge::PastQuiet => SweepDecision::Wait,
                SweepAge::PastSafety => SweepDecision::RunFull,
            },
        },
    }
}

/// Reads the elapsed time since the last full sweep finished as the coarse age
/// `decide_sweep` takes.
pub fn classify_sweep_age(elapsed: Duration) -> SweepAge {
    if elapsed >= SWEEP_SAFETY_WINDOW {
        SweepAge::PastSafety
    } else if elapsed >= SWEEP_QUIET_WINDOW {
        SweepAge::PastQuiet
    } else {
        SweepAge::Fresh
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decide_index_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_decide_index as fam;
        fam::replay(
            |input: &fam::Input<Backlog, RequestActivity, TailOwnership, TriggerKind>| {
                decide_index(
                    input.backlog,
                    input.activity,
                    input.trigger,
                    input.ownership,
                )
            },
        );
    }

    #[test]
    fn decide_rebuild_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_decide_rebuild as fam;
        fam::replay(
            |input: &fam::Input<CutCheck, RequestActivity, SessionContents, TriggerKind>| {
                decide_rebuild(input.cut, input.activity, input.trigger, input.contents)
            },
        );
    }

    #[test]
    fn decide_sweep_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_decide_sweep as fam;
        fam::replay(|input: &fam::Input<SweepAge, SweepCause, SweepOwed>| {
            decide_sweep(input.cause, input.owed, input.age)
        });
    }

    #[test]
    fn sweep_age_boundaries_match_the_windows() {
        assert_eq!(classify_sweep_age(Duration::ZERO), SweepAge::Fresh);
        assert_eq!(
            classify_sweep_age(SWEEP_QUIET_WINDOW - Duration::from_secs(1)),
            SweepAge::Fresh
        );
        assert_eq!(classify_sweep_age(SWEEP_QUIET_WINDOW), SweepAge::PastQuiet);
        assert_eq!(
            classify_sweep_age(SWEEP_SAFETY_WINDOW - Duration::from_secs(1)),
            SweepAge::PastQuiet
        );
        assert_eq!(
            classify_sweep_age(SWEEP_SAFETY_WINDOW),
            SweepAge::PastSafety
        );
        assert_eq!(
            decide_sweep(
                SweepCause::Tick,
                SweepOwed::Settled,
                classify_sweep_age(SWEEP_SAFETY_WINDOW)
            ),
            SweepDecision::RunFull
        );
    }

    #[test]
    fn decide_commit_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_decide_commit as fam;
        fam::replay(|input: &fam::Input<CutCheck, WatermarkCheck>| {
            decide_commit(input.check, input.cut)
        });
    }

    #[test]
    fn import_owns_index_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_import_owns_index as fam;
        fam::replay(|input: &fam::Input<TailOwnership>| {
            import_owns_index(
                input.messages,
                input.source_covers_index,
                input.last_import_failed,
            )
        });
    }
}
