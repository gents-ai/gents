use anyhow::Result;
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::message::Message;
use serde::{Deserialize, Serialize};

use gents_store::graphql::escape_graphql_string;

mod archive;
pub mod attachments;
pub mod caused;
pub mod message;
pub mod origin;
pub mod plugin_effect_rows;
pub mod tool_output_rows;
pub mod tool_presentation;
mod transcript_page;
pub use archive::set_session_archived_on;
mod compaction_entries;
#[cfg(feature = "embedded-node")]
mod control;
pub mod fork;
#[cfg(test)]
mod fork_publication_tests;
mod history;
pub mod interrupt_marker;
pub mod message_times;
mod notice_placement;
pub use notice_placement::{kept_after, place_notices, LogRow, Placed, Sight};
#[cfg(test)]
mod model_test_support;
pub mod observations;
pub mod output;
pub mod output_render;
mod preview;
pub mod provider_context_reduction;
mod prune_entries;
pub mod question;
pub(crate) use preview::{request_preview_in_txn, visible_reply_preview};
#[cfg(test)]
mod output_replay_tests;
pub mod query;
mod request_output;
pub mod retention;
mod rows;
mod sessions;
pub use sessions::{close_session_with_access, recover_agent_session_relationships_with_access};
pub mod recap_text;
pub mod title_text;
pub use title_text::display_session_title;
#[cfg(any(test, feature = "test-fixtures"))]
mod history_fixture;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod output_replay_fixture;
#[cfg(test)]
mod tests;
#[cfg(any(test, feature = "test-fixtures"))]
pub use history_fixture::import_history_observation_as;
#[cfg(any(test, feature = "test-fixtures"))]
pub use history_fixture::publish_signed_history;
#[cfg(any(test, feature = "test-fixtures"))]
pub use history_fixture::{import_history_observation, HistoryObservation, HistoryObservationRows};
#[cfg(any(test, feature = "test-fixtures"))]
pub use history_fixture::{
    signed_claimed_authored_request, signed_claimed_authored_request_with_retry,
};

pub use crate::tool_call::query::result::{
    load_tool_call_arguments, load_tool_call_presentation, load_tool_call_result,
    CanonicalToolCallPresentation,
};
#[cfg(test)]
pub(crate) use compaction_entries::load_prompt_compaction_state;
pub use compaction_entries::load_prompt_compaction_state_with_access;
pub use compaction_entries::{compaction_key, load_compaction_entries};
pub use compaction_entries::{save_exact_compaction_entry, NewExactSessionCompaction};
pub use compaction_entries::{
    CompactionCursorNamesNoMessage, CompactionCursorRegression, CompactionIntegrityConflict,
    StaleCompactionGeneration,
};
#[cfg(all(test, feature = "embedded-node"))]
pub(crate) use control::stage_session_resume_in_txn;
#[cfg(feature = "embedded-node")]
pub use control::{
    resume_session_with_access, stop_session_with_access, SessionControlError,
    SessionExecutionWitness,
};
pub use fork::message_tool_references;
pub use fork::{
    fork_edit_on, fork_on, is_user_turn, publish_fork_relationships, ForkBoundary, ForkError,
    ForkOutcome, ForkParams, ForkRelationshipIntent,
};
#[cfg(feature = "embedded-node")]
pub use history::load_history;
#[cfg(any(test, feature = "test-fixtures"))]
pub use history::load_history_with_access;
pub use history::load_recent_sequenced_history_on;
#[cfg(feature = "embedded-node")]
pub use history::load_sequenced_history_for_request;
pub use history::load_sequenced_history_projection_on;
pub use history::sequence_message_key;
#[cfg(feature = "embedded-node")]
pub use history::{resumed_request_has_published_input, retry_has_published_input};
pub use observations::load_latest_requests_in_txn;
pub use observations::load_recent_titles_for_agent;
#[cfg(feature = "embedded-node")]
pub use observations::load_session_current_hop;
pub use observations::load_session_current_hop_in_txn;
pub(crate) use observations::{
    advance_refused_request_observation_in_txn, advance_session_request_observation_in_txn,
    load_scoped_request_facts_in_txn,
};
pub use observations::{apply_title_in_txn, rename_session_on};
pub use observations::{
    derive_session_preview, refresh_session_request_observation_in_txn,
    session_needs_generated_title, session_recap_need, update_session_recap_with_source,
    update_session_title_with_source, GeneratedTitleNeed, RecapNeed, SessionRequestRefresh,
    REFUSAL_PROJECTION_EVENT_TARGET,
};
pub use observations::{
    load_latest_request, load_latest_request_in_state, load_latest_request_in_txn,
    load_latest_requests_per_session, SessionRequestFact,
};
#[cfg(test)]
pub(crate) use output::count_capture_row_queries;
#[cfg(any(test, feature = "test-fixtures"))]
pub use output::count_request_output_scans;
#[cfg(test)]
pub(crate) use output::count_source_output_queries;
pub use output::reader::load_canonical_message;
#[cfg(feature = "embedded-node")]
pub use output::reader::load_canonical_message_from_node;
#[cfg(any(test, feature = "test-fixtures"))]
pub use output::reader::load_canonical_payload_from_access;
pub(crate) use output::reader::load_canonical_payload_in_txn;
pub(crate) use output::reader::load_canonical_payload_with_access;
pub use output::reader::load_output_segment_in_txn;
pub use output::reader::load_source_rows_in_txn;
pub use output::replay_request::validate_canonical_replay_boundary;
pub use output::replay_tags::resolve_canonical_replay_tags_on;
pub use output::CanonicalOutputReadError;
pub use output::CanonicalReplayScope;
#[cfg(any(test, feature = "test-fixtures"))]
pub use output::{count_source_payload_bytes, count_source_rows_decoded};
pub use output::{
    reader::load_canonical_message_in_txn, reader::load_request_headers_in_txn,
    reader::TxnCanonicalReader,
};
pub use prune_entries::{
    load_plugin_child_tool_names, load_prompt_prune_state_with_access, prune_key,
    save_prune_entry_with_access, InvalidPruneCursor, InvalidPruneSourceVersions, NewSessionPrune,
    PromptPruneState, PruneBelowReclaimFloor, PruneEntry, PruneIntegrityConflict,
    StalePruneGeneration,
};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use query::load_session_agent_did;
#[cfg(feature = "embedded-node")]
pub use query::require_session;
#[cfg(feature = "embedded-node")]
pub use query::session_is_stopped;
pub use query::session_stopped_in_txn;
pub use query::{
    client_requester_scope, client_session_scope, public_request_filter, ClientSessionScope,
};
#[cfg(feature = "embedded-node")]
pub use query::{load_session_agent_selection, load_session_requester_scope};
pub use request_output::canonical_read_loading;
pub use request_output::{
    observe_request_output, CanonicalPresentation, CanonicalRequestOutput, CanonicalSelectedSource,
};
#[cfg(feature = "embedded-node")]
pub use sessions::max_sequence_as;
pub(crate) use sessions::{
    ensure_reserved_session_in_txn, finalize_agent_new_session_in_txn,
    finalize_plugin_job_session_in_txn, finalize_reserved_runtime_session_in_txn,
    reopen_session_in_txn, stage_agent_new_session_in_txn, stage_plugin_job_session_in_txn,
    touch_session_in_txn,
};
pub use sessions::{
    ensure_session_in_txn, grant_created_session_relationships,
    stage_created_session_relationships_in_txn, NewAgentSession,
};
pub use transcript_page::HistorySelection;

#[cfg(any(test, feature = "test-fixtures"))]
pub use sessions::max_sequence;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompactionEntry {
    pub session_id: String,
    pub sequence: u32,
    pub summary: String,
    pub files_read: Vec<String>,
    pub files_modified: Vec<String>,
    pub messages_compacted: u32,
    /// Inclusive canonical `AgentMessage.sequence` cursor for the cumulative
    /// compacted provider prefix. Storage decoding remains nullable so missing
    /// cursors can be rejected explicitly at the validation boundary.
    pub compacted_through_sequence: Option<u32>,
    /// Exact pinned `(doc_id, sequence, commit_cid)` versions of the source
    /// `AgentMessage` documents covered by this compaction entry.
    #[serde(default)]
    pub source_message_versions: Vec<gents_protocol::transcript::TranscriptFactRef>,
    pub original_tokens: usize,
    pub compacted_tokens: usize,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromptCompactionState {
    pub summaries: Vec<String>,
    pub files_read: Vec<String>,
    pub files_modified: Vec<String>,
    pub total_messages_compacted: usize,
    pub compacted_through_sequence: Option<u32>,
    /// Canonical fingerprint of the complete ordered compaction generation
    /// used to build this prompt. Writers compare it transactionally before
    /// appending so two reductions of the same generation cannot both land.
    pub generation: String,
    /// Number of active `CompactionEntry` rows in this generation, used by
    /// `PruneEntry` commits to fence against concurrent compaction.
    pub generation_len: usize,
    /// False when a background transcript cutoff selected an older compatible
    /// compaction generation. Such a request may read that generation but must
    /// not append a new compaction to the live session chain.
    pub is_latest_generation: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct SequencedMessage {
    pub completion_notice: Option<gents_protocol::background_completion::CompletionNotice>,
    pub document_id: String,
    /// Provider source derived from this header's exact reconstructed closes,
    /// never its native bytes or provider-generated message ID.
    pub provider_source: Option<gents_loop::claude_messages_body::ReplayTag>,
    /// The validated origin header for forks; never a provider-assigned ID.
    pub canonical_header_doc_id: Option<String>,
    /// Request document that produced this message, when known.
    pub request_doc_id: Option<String>,
    /// True when this row is a runtime-published `<context>` message identified
    /// by canonical key (`SessionFork.runtimeContextKey`), never text delimiters.
    pub is_runtime_context: bool,
    /// Original native block positions, before any provider-view rewrite.
    pub block_indices: Vec<usize>,
    pub sequence: u32,
    /// Compaction cursors that leave this notice in the history although they
    /// cover its sequence: they cover rows it now follows.
    pub held: Option<std::ops::Range<u32>>,
    pub message: Message,
    /// The request whose content the user wrote in this row. Compaction keeps such rows and never recognises them by text.
    pub user_request_doc_id: Option<String>,
}

#[cfg(test)]
mod revoke_follows_grant_tests;
#[cfg(test)]
mod user_title_tests;

pub use sessions::stage_session_relationships_in_txn;

#[cfg(any(test, feature = "test-fixtures"))]
pub use output::record_source_read;
