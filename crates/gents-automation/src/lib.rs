//! Automation layer: triggers, callbacks, lifecycle hooks, and Goals.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Automation/`; test fixtures live in `src/test_support/` (`test-fixtures`).

#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
pub mod triggers;

#[cfg(test)]
mod documents_references_tests;

#[cfg(test)]
mod goal_budget_limited_tests;

#[cfg(test)]
mod goal_pushdown_runtime_tests;

#[cfg(test)]
mod interrupt_scope_tests;

#[cfg(test)]
mod session_claim_tests;

#[cfg(test)]
mod session_client_tests;

#[cfg(test)]
mod streaming_auxiliary_tests;
