mod apply_txn;
mod auto_commit;
mod body_verification;
#[cfg(any(test, feature = "test-fixtures"))]
mod change_fault;
pub mod configuration_admission;
mod configuration_reader;
#[cfg(feature = "embedded-node")]
pub mod configuration_rows;
mod cursor;
mod delete_confirmation;
mod execute;
#[cfg(any(test, feature = "test-fixtures"))]
mod fault_injection;
mod finalize;
#[cfg(feature = "embedded-node")]
mod gate;
mod home_provider;
#[cfg(feature = "embedded-node")]
mod managed_relations;
mod native;
mod owned_rows;
mod owner_staged;
mod pack_interpreter;
mod rollback;
mod runtime_actor_authority;
mod runtime_hop_cap;
#[cfg(feature = "embedded-node")]
mod runtime_metadata;
mod runtime_use;
mod telemetry;
mod transact;
mod transact_entry;
#[cfg(feature = "embedded-node")]
mod verified_edit_request;
mod verified_pack;
#[cfg(feature = "embedded-node")]
mod verified_request;

use std::time::Duration;

use super::graphql;
use super::retry;
use super::{
    graphql_api_base, ConfigAccess, ConfigClientError, GraphqlEndpoint, TransactionFailure,
};

pub use apply_txn::ConfigApplyTxn;
pub(crate) use auto_commit::ReadAccess;
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) use change_fault::before_relationship_change_for_test;
#[cfg(any(test, feature = "test-fixtures"))]
pub use change_fault::{RelationshipChange, RelationshipChangeKind, RelationshipMatch};
pub use cursor::ConfigCursor;
#[cfg(feature = "embedded-node")]
pub use execute::reconcile_tool_permissions_as_node;
pub use execute::{ActorRelationship, ResourceRelationship};
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) use fault_injection::record_statement;
#[cfg(any(test, feature = "test-fixtures"))]
pub use fault_injection::NativeOperationObservation;
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
pub use fault_injection::{arm_node_operation_commit_timeout, NodeOperationFaultHandle};
#[cfg(any(test, feature = "test-fixtures"))]
pub use fault_injection::{count_statements, StatementCounts};
#[cfg(feature = "embedded-node")]
pub use gate::LocalConfigAccess;
pub use native::{NativeOperationAbandoned, ReentrantEmbeddedWrite};
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) fn abandoned_operation_for_test(
    phase: fn(NativeOperationAbandoned) -> ConfigClientError,
) -> ConfigClientError {
    native::native_operation_abandoned(phase)
}
pub use owned_rows::{OwnedRows, OwnedRowsQuery};
pub(super) use owner_staged::OwnerStagedRevocations;
pub(super) use owner_staged::StagedRelation;
pub use owner_staged::{CallbackAgentSelection, EventCursorSeedOutcome};
pub use runtime_actor_authority::{
    actor_admitted, check_runtime_actor_authority, ensure_access_for_runtime_path,
    is_runtime_actor_authority_error, required_authority, ActingPrincipal, RequiredAuthority,
    RuntimeActorAuthorityError, RuntimePath,
};
#[cfg(feature = "embedded-node")]
pub use runtime_actor_authority::{classify_acting_principal, ensure_runtime_path_actor};
pub use runtime_hop_cap::RuntimeHopCapError;
#[cfg(test)]
pub(super) use transact::client_signed_write_may_retry;
pub use transact::{IdempotentTransactionRetry, TransactionFinalityError};
pub use verified_pack::{VerifiedPackTransactionError, VerifiedPackTxn};

/// Tracing target of DefraDB transaction and read telemetry; tests observe it by this name.
pub const TRACING_TARGET: &str = module_path!();

#[cfg(all(test, feature = "embedded-node"))]
use super::write_telemetry::WriteOperation;
#[cfg(all(test, feature = "embedded-node"))]
use apply_txn::{EmbeddedTransactionPurpose, TxnBackend};
#[cfg(all(test, feature = "embedded-node"))]
use fault_injection::{
    BoundaryPause, EmbeddedFinalizationBoundary, EmbeddedFinalizationLifecycle,
    EMBEDDED_FINALIZATION_LIFECYCLE, EMBEDDED_FINALIZATION_PAUSE,
};
#[cfg(all(test, feature = "embedded-node"))]
use gate::{
    existing_mutation_write_gate, mutation_write_gate, MutationWriteGate, MutationWriteGuard,
    MUTATION_WRITE_GATE_CAPACITY,
};
#[cfg(all(feature = "embedded-node", any(test, feature = "test-fixtures")))]
use native::NativeOperationTracker;
#[cfg(all(test, feature = "embedded-node"))]
use rollback::RollbackDropCleanupPause;
#[cfg(all(test, feature = "embedded-node"))]
use rollback::{begin_embedded_owned, cleanup_while_holding_write_gate};
#[cfg(all(test, feature = "embedded-node"))]
use transact::{transact_owned, TransactionMode, TransactionOutcome};

type Result<T, E = ConfigClientError> = std::result::Result<T, E>;

/// Failure of a stable-id receipt write: the write itself, or the caller's
/// receipt read after an ambiguous attempt.
/// The receipt read is the caller's own query, so its failure stays opaque.
#[derive(Debug, thiserror::Error)]
pub enum ReceiptWriteError {
    #[error("{0}")]
    Write(#[from] ConfigClientError),
    #[error("checking stable write receipt")]
    Receipt(#[source] Box<dyn std::error::Error + Send + Sync>),
}

// Bound every phase retaining a mutation gate permit so one wedged
// transaction cannot stop response progress, recovery, and hydration.
pub const EMBEDDED_TRANSACTION_STORAGE_STEP_TIMEOUT: Duration = Duration::from_secs(60);
const EMBEDDED_TRANSACTION_CALLBACK_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const EMBEDDED_TRANSACTION_ROLLBACK_TIMEOUT: Duration = Duration::from_secs(15);

fn embedded_phase_timeout(phase: &'static str, timeout: Duration) -> ConfigClientError {
    tracing::error!(
        phase,
        timeout_ms = u64::try_from(timeout.as_millis()).unwrap_or(u64::MAX),
        "embedded DefraDB canonical write phase timed out"
    );
    retry::transaction_storage_failure(ConfigClientError::PhaseTimeout { phase, timeout })
}

#[cfg(all(test, feature = "embedded-node"))]
#[path = "txn_owner_tests.rs"]
mod owner_tests;

#[cfg(all(test, feature = "embedded-node"))]
#[path = "txn_native_completion_conformance.rs"]
mod native_completion_conformance;

#[cfg(all(test, feature = "embedded-node"))]
#[path = "txn_native_claim_lifetime_conformance.rs"]
mod native_claim_lifetime_conformance;

#[cfg(all(test, feature = "embedded-node"))]
#[path = "receipt_owner_tests.rs"]
mod receipt_owner_tests;

#[cfg(all(test, feature = "embedded-node"))]
#[path = "txn_stream_waiter_conformance.rs"]
mod stream_waiter_conformance;

#[cfg(all(test, feature = "embedded-node"))]
mod access_classification_tests;

#[cfg(all(test, feature = "embedded-node"))]
mod variable_tests;

#[cfg(all(test, feature = "embedded-node"))]
mod hot_counter_replay;
#[cfg(all(test, feature = "embedded-node"))]
mod pushdown_tests;
#[cfg(all(test, feature = "embedded-node"))]
mod relationship_tests;
