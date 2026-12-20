//! Inference layer: inference backends, accounts, credential resolution, admission, and provider clients.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Inference/`; test fixtures live in `src/test_support/` (`test-fixtures`).

// The recovery tests hold a home whose DefraDB node nests deeper than the default limit.
#![recursion_limit = "256"]
#![cfg_attr(
    not(feature = "embedded-node"),
    allow(dead_code, unused_imports, irrefutable_let_patterns)
)]

pub mod accounts;
pub mod admission;
pub mod auth;
pub mod backends;
pub mod claude_gateway_login;
pub mod clients;
pub mod compaction;
pub mod connection_fingerprint;
pub mod inference_observation;
#[cfg(feature = "provider-clients")]
pub mod llm;
pub mod operations;
pub mod profile_switch;
pub mod rendered_request;
pub mod resolved;
pub mod served_target;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
pub mod trace_context;
pub mod usage_observation;
pub mod usage_read;
pub mod usage_refusal;
pub mod views;

#[cfg(test)]
mod documents_selection_tests;

#[cfg(test)]
mod provider_selection_tests;

#[cfg(test)]
mod documents_desired_state_tests;

#[cfg(test)]
mod config_store_pushdown_tests;

#[cfg(test)]
mod access_classification_tests;
