mod apply_txn;
mod auto_commit;
mod body_verification;
#[cfg(any(test, feature = "test-fixtures"))]
mod change_fault;
mod configuration_reader;
mod cursor;
mod delete_confirmation;
mod execute;
#[cfg(any(test, feature = "test-fixtures"))]
mod fault_injection;
mod finalize;
mod gate;
mod home_provider;
mod native;
mod owner_staged;
mod pack_interpreter;
mod rollback;
mod runtime_actor_authority;
mod runtime_hop_cap;
mod runtime_metadata;
mod runtime_use;
mod telemetry;
mod transact;
mod transact_entry;
mod verified_edit_request;
mod verified_pack;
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
pub use execute::{reconcile_tool_permissions_as_node, ResourceRelationship};
#[cfg(any(test, feature = "test-fixtures"))]
pub(super) use fault_injection::record_statement;
#[cfg(any(test, feature = "test-fixtures"))]
pub use fault_injection::NativeOperationObservation;
#[cfg(any(test, feature = "test-fixtures"))]
pub use fault_injection::{count_statements, StatementCounts};
pub use gate::LocalConfigAccess;
pub use native::{NativeOperationAbandoned, ReentrantEmbeddedWrite};

#[cfg(any(test, feature = "test-fixtures"))]
pub(super) fn abandoned_operation_for_test(
    phase: fn(NativeOperationAbandoned) -> ConfigClientError,
) -> ConfigClientError {
    native::native_operation_abandoned(phase)
}
pub use owner_staged::CallbackAgentSelection;
pub(super) use owner_staged::OwnerStagedRevocations;
pub(super) use owner_staged::StagedRelation;
pub use runtime_actor_authority::{
    actor_admitted, check_runtime_actor_authority, classify_acting_principal,
    ensure_access_for_runtime_path, ensure_runtime_path_actor, is_runtime_actor_authority_error,
    required_authority, ActingPrincipal, RequiredAuthority, RuntimeActorAuthorityError,
    RuntimePath,
};
#[cfg(test)]
pub(super) use transact::client_signed_write_may_retry;
pub use transact::{IdempotentTransactionRetry, TransactionFinalityError};
pub use verified_pack::{VerifiedPackTransactionError, VerifiedPackTxn};

/// Tracing target of DefraDB transaction and read telemetry; tests observe it by this name.
pub const TRACING_TARGET: &str = module_path!();

#[cfg(test)]
use super::write_telemetry::WriteOperation;
#[cfg(test)]
use apply_txn::{EmbeddedTransactionPurpose, TxnBackend};
#[cfg(test)]
use fault_injection::{
    BoundaryPause, EmbeddedFinalizationBoundary, EmbeddedFinalizationLifecycle,
    EMBEDDED_FINALIZATION_LIFECYCLE, EMBEDDED_FINALIZATION_PAUSE,
};
#[cfg(test)]
use gate::{
    existing_mutation_write_gate, mutation_write_gate, MutationWriteGate, MutationWriteGuard,
    MUTATION_WRITE_GATE_CAPACITY,
};
#[cfg(any(test, feature = "test-fixtures"))]
use native::NativeOperationTracker;
#[cfg(test)]
use rollback::RollbackDropCleanupPause;
#[cfg(test)]
use rollback::{begin_embedded_owned, cleanup_while_holding_write_gate};
#[cfg(test)]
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

#[cfg(test)]
#[path = "txn_owner_tests.rs"]
mod owner_tests;

#[cfg(test)]
#[path = "txn_native_completion_conformance.rs"]
mod native_completion_conformance;

#[cfg(test)]
#[path = "txn_native_claim_lifetime_conformance.rs"]
mod native_claim_lifetime_conformance;

#[cfg(test)]
#[path = "receipt_owner_tests.rs"]
mod receipt_owner_tests;

#[cfg(test)]
#[path = "txn_stream_waiter_conformance.rs"]
mod stream_waiter_conformance;

#[cfg(test)]
mod access_classification_tests;

#[cfg(test)]
mod variable_tests;

#[cfg(test)]
mod hot_counter_replay;
#[cfg(test)]
mod pushdown_tests;
#[cfg(test)]
mod relationship_tests;
