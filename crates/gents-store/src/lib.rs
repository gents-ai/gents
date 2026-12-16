//! Store layer: DefraDB access, transactions, identity, custody, and ACP authorization.
//!
//! Lean models live in `crates/gents/proofs/Proofs/Store/`; test fixtures live in `src/test_support/` (`test-fixtures`).

pub mod acp_telemetry;
pub mod agent_identity_watch;
pub mod client_error;
pub mod client_journal;
pub mod collection;
pub mod config_client;
pub mod drop_cleanup;
pub mod edge_runtime;
pub mod graphql;
#[cfg(feature = "http-server")]
pub mod http_server;
pub mod identity;
pub mod local;
pub mod native_spawn;
#[cfg(feature = "p2p")]
pub mod node_access;
pub mod node_extension;
pub mod node_scope;
pub mod provenance;
pub mod runtime_status;
pub mod schema;
pub mod service;
pub mod subscription_source;
#[cfg(any(test, feature = "test-fixtures"))]
#[doc(hidden)]
pub mod test_support;
pub mod views;
pub mod ws;
