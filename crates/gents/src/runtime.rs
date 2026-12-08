pub mod agent;
pub(crate) mod background_completion_observer;
pub mod embedded;
pub mod lifecycle_hooks;
pub mod native_logging;
pub(crate) mod node_readiness_publisher;
pub mod node_start;
pub mod oneshot;
pub(crate) mod session_search_indexer;
#[cfg(feature = "vera")]
pub mod shared_home;
pub mod shutdown;
#[cfg(any(all(target_os = "linux", feature = "vera"), test))]
pub(crate) mod sleep_handover;
pub mod startup_readiness;
pub mod startup_recovery;
pub(crate) mod status;
pub mod storage_fault;
