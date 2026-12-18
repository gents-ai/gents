//! Session layer: requests, sessions, execution leases, workspaces, and the lifecycle hook seam.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Session/`; test fixtures live in `src/test_support/` (`test-fixtures`).

#![cfg_attr(
    not(feature = "embedded-node"),
    allow(dead_code, unused_imports, irrefutable_let_patterns)
)]

pub mod agent_operations;
pub mod background_diagnostics;
pub mod command_policy;
pub mod defra_tools;
pub mod exec;
pub mod file_contents;
pub mod goal_history;
#[cfg(feature = "embedded-node")]
pub mod goal_tools;
pub mod log_rate;
pub mod mcp;
pub mod native_logging;
pub mod operations;
pub mod plugin_approval;
pub mod request;
pub mod session;
pub mod surface_root;
pub mod task_run;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_support;
pub mod tool_call;
pub mod tool_control;
pub mod usage;
pub mod views;
pub mod workspace;

#[cfg(test)]
mod documents_task_selection_tests;

#[cfg(test)]
mod access_classification_tests;
