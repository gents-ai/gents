//! Observe layer: run timelines, trace export, projections, and file inventory.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Observe/`; test fixtures live in `src/test_support/` (`test-fixtures`).

#![cfg_attr(
    not(feature = "embedded-node"),
    allow(dead_code, unused_imports, irrefutable_let_patterns)
)]

pub mod client_file_review;
pub mod client_inference;
pub mod client_operations;
pub mod client_projection;
pub mod client_runtime;
pub mod client_tools;
pub mod client_workspace;
pub mod dataset_export;
pub mod file_inventory;
pub mod goal;
pub mod job_view;
pub mod lifecycle_hooks;
pub mod observe;
pub mod operations;
pub mod session_review;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
pub mod triggers;
pub mod views;
