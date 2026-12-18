#[cfg(feature = "provider-clients")]
mod client;
mod config;
#[cfg(feature = "provider-clients")]
mod controller;
#[cfg(feature = "provider-clients")]
pub(crate) mod permit;
#[cfg(feature = "provider-clients")]
mod persistence;
#[cfg(feature = "provider-clients")]
mod pools;
#[cfg(feature = "provider-clients")]
mod recovery;
#[cfg(feature = "provider-clients")]
mod registry;
#[cfg(feature = "provider-clients")]
mod resumed;
#[cfg(feature = "provider-clients")]
mod slot_accounting;
#[cfg(feature = "provider-clients")]
pub(crate) mod stream_guard;

#[cfg(feature = "provider-clients")]
pub use client::AdmittedCompletionModel;
#[cfg(feature = "provider-clients")]
pub(crate) use client::{AdmissionError, AdmittedCallError};
pub(crate) use config::backend_connection_fingerprint;
pub use config::exportable_backend_fingerprint;
pub use config::BackendAvailability;
pub use config::{document_configured_from_fields, BackendAdmissionConfig};
#[cfg(feature = "provider-clients")]
pub(crate) use persistence::ProviderCallUsage;
#[cfg(feature = "provider-clients")]
pub use pools::{BackendCallAdmission, BackendCallPermit, BackendCallPools, BackendCallRefused};
#[cfg(feature = "provider-clients")]
pub use recovery::{InferenceCall, InferenceCallRecoveryReport};
#[cfg(feature = "provider-clients")]
pub use registry::AdmissionRegistry;
#[cfg(feature = "provider-clients")]
pub use resumed::last_recorded_call_seq;
#[cfg(feature = "provider-clients")]
pub use slot_accounting::call_state_holds_backend_slot;

/// The recovery and persistence owners' items that full-request tests above
/// this crate drive, because a request exists only in higher layers.
#[cfg(all(feature = "provider-clients", any(test, feature = "test-fixtures")))]
pub mod recovery_fixtures {
    pub use super::controller::{InferenceCallRecord, PendingCallMetadata};
    pub use super::permit::recorded_failure;
    pub use super::persistence::{persist_existing_call_terminal, ProviderCallUsage};
    pub use super::recovery::{
        load_stale_inference_calls, lookup_parent_request, recover_inference_call_row,
        recovery_outcome, InferenceRecoveryOutcome, StaleInferenceCallRow,
    };
}

#[cfg(all(test, feature = "provider-clients"))]
pub(crate) mod tests;

#[cfg(all(test, feature = "provider-clients"))]
mod slot_accounting_tests;

#[cfg(all(test, feature = "provider-clients"))]
mod usage_refusal_tests;
