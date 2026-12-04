pub mod access;
#[cfg(feature = "vera")]
pub mod account_recovery;
mod agent_identity;
pub mod client_access;
#[cfg(feature = "vera")]
pub mod device_removal;
pub mod enrollment;
#[cfg(feature = "vera")]
pub mod enrollment_pairing;
pub mod explorer;
pub mod file_inventory;
pub mod fleet;
pub mod fleet_slots;
mod goal_control;
pub mod gzip_requests;
pub mod healthz;
pub mod identity_decide;
pub mod inference;
pub mod inference_activity;
pub mod liveness;
pub mod mcp_pool;
pub mod mcp_server;
pub mod metrics_scrape;
mod owed_settlement;
pub mod pack_install;
pub mod pack_install_client;
pub mod pack_record;
pub mod pack_release;
mod pack_watch;
pub mod pack_wire_client;
pub mod private_reader;
pub mod prometheus;
pub mod router;
pub mod runtime_control;
pub mod self_view;
pub mod sessions;
pub mod shutdown_streams;
pub mod version;

pub use router::runtime_contract_router;
