//! Background and on-demand BM25 + DiskANN indexing for native Gents sessions.
//!
//! Writes `SessionSearchChunk` projections parented to `AgentSession` using the
//! same hybrid index queried by `sessions search`. Pure scheduling and
//! commit-fencing decisions live in `Proofs/Session/SearchIndex.lean`; their
//! concurrent interleaving is model-checked in
//! `crates/gents/proofs/tla/SessionSearchIndexer.tla`.

mod chunk_text;
mod indexer;
pub mod policy;

pub use indexer::{
    index_session, index_sessions_by_ids, reindex_sessions, SessionIndexError, SessionIndexOptions,
    SessionIndexOutcome, SessionIndexSummary, SessionIndexTarget,
};
pub use policy::{
    classify_backlog, classify_sweep_age, classify_watermark, decide_commit, decide_index,
    decide_rebuild, decide_sweep, Backlog, CommitDecision, CutCheck, IndexDecision,
    RebuildDecision, RequestActivity, SessionContents, SweepAge, SweepCause, SweepDecision,
    SweepOwed, TailOwnership, TriggerKind, WatermarkCheck, LIVE_BATCH_MIN_MESSAGES,
    SWEEP_QUIET_WINDOW, SWEEP_SAFETY_WINDOW,
};
