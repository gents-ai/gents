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

pub(crate) fn recut_import(cut: CutCheck, covers_indexed: bool) -> bool {
    cut == CutCheck::Stale && covers_indexed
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
    fn decide_commit_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_decide_commit as fam;
        fam::replay(|input: &fam::Input<CutCheck, WatermarkCheck>| {
            decide_commit(input.check, input.cut)
        });
    }

    #[test]
    fn recut_import_matches_lean_model() {
        use gents_lean_vocab::families::session_search_index_recut_import as fam;
        fam::replay(|input: &fam::Input<CutCheck>| recut_import(input.cut, input.covers_indexed));
    }
}
