use anyhow::{Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequestRow;
use serde_json::Value;

use gents_protocol::row::AgentRequest;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::escape_graphql_string;

use super::ExecutionOrigin;
use gents_protocol::request_lifecycle::EnqueuedAgentRequest;

#[cfg(feature = "embedded-node")]
mod atomic_inputs;
mod coalescing;
mod draining;
mod edit_submission;
#[cfg(feature = "embedded-node")]
mod enqueue;
mod folding;
mod input;
mod intake;
mod management;
pub mod mutation;
mod position;
#[cfg(test)]
pub(crate) use position::PositionError;
mod submission;

#[cfg(feature = "embedded-node")]
pub use atomic_inputs::background_completion_gate;
#[cfg(feature = "embedded-node")]
pub use atomic_inputs::next_append_sequence_in_transaction;
#[cfg(feature = "embedded-node")]
pub use atomic_inputs::persist_background_completion_with_message_canonical_with_access;
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use atomic_inputs::persist_background_completion_with_message_waking_with_access;
#[cfg(feature = "embedded-node")]
use atomic_inputs::steering_transaction_attempt;
#[cfg(feature = "embedded-node")]
pub use atomic_inputs::{
    BackgroundCompletionNotification, SequenceExhausted, ToolNotificationPublication,
};
pub use coalescing::parent_agent_did;
pub use coalescing::supersede_pending_mutation;
use coalescing::{queue_row_to_enqueued_request, row_matches_coalesced_source_and_key};
#[cfg(feature = "embedded-node")]
pub use coalescing::{
    reconcile_coalesced_pending_request, reconcile_coalesced_pending_request_for_with_access,
};
pub use draining::drain_all_pending_session_requests_in_txn;
pub use edit_submission::{
    publish_edit_command, submit_pending_user_edit, submit_pending_user_steer, SteeredMessage,
};
#[cfg(feature = "embedded-node")]
pub use enqueue::enqueue_local_steering_request;
#[cfg(all(test, feature = "embedded-node"))]
pub(crate) use enqueue::enqueue_steering_request;
#[cfg(feature = "embedded-node")]
pub use folding::fold_candidates;
pub(crate) use folding::folded_request_doc_id;
pub use folding::load_inputs_folded_into_retry_chain;
pub(crate) use folding::PendingInputChanged;
pub use folding::FOLDED_REASON;
#[cfg(feature = "embedded-node")]
pub(crate) use folding::{
    consume_folded_in_txn, ensure_folded_consumed_in_txn, select_fold_in_claim_txn,
    FoldedConsumption,
};
pub use folding::{
    folded_input_key, heads_user_turn, load_consumed_folded_inputs, load_inputs_folded_into,
    FoldedInput,
};
pub use gents_protocol::request_input::{QueuePolicy, QueueSource, RequestInput, RequestQueue};
#[cfg(any(test, feature = "test-fixtures"))]
pub use input::queue_is_automated_wakeup;
pub use input::row_is_automated_wakeup;
pub(crate) use input::{
    background_wake_queue, is_automated_wakeup, is_scheduled_automated_wake, row_queue,
};
#[cfg(any(test, feature = "test-fixtures"))]
pub use intake::pending_in_txn;
pub(crate) use intake::{pending_ids_in_txn, pending_with_new_candidate_in_txn};
#[cfg(any(test, feature = "test-fixtures"))]
pub use intake::{pending_rows_in_txn, steering_compatible};
pub use intake::{steer_reachable, SteerAdmissionRefusal};
#[cfg(feature = "embedded-node")]
pub use intake::{steering_inputs, steering_snapshot};
pub use management::{
    apply_pending_user_edit_in_txn, persisted_replacements_in_txn,
    validate_pending_user_edit_in_txn, PersistedReplacements,
};
pub use management::{
    pending_removal_completed_in_txn, pending_steer_edit, pending_user_queue,
    pending_user_queue_projection, prepare_pending_user_edit, PendingQueueEntry,
    PendingQueueProjection, PendingQueueSnapshot, REMOVED_REASON, REPLACED_REASON,
};
#[cfg(test)]
use management::{replace_pending_user_messages, PendingEditActor};
pub use management::{PendingMessageEdit, PendingQueueEdit, PendingQueueReceipt};
use mutation::build_session_request_at_hop_with_signer;
#[cfg(test)]
use mutation::session_request_create_mutation;
use mutation::SessionRequestFields;
pub(crate) use position::effective_slots;
pub use position::validate_position;
pub use submission::{prepare_user_message_input, queue_user_message_input, UserMessageInputError};

#[derive(Debug)]
pub struct EnqueuedBackgroundCompletionInput {
    pub request: Option<EnqueuedAgentRequest>,
    #[cfg(any(test, feature = "test-fixtures"))]
    pub message_sequence: u32,
    pub created_request: bool,
    pub settled_without_wake_reason: Option<String>,
}

#[cfg(test)]
mod tests;
