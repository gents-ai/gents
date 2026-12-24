use serde::{Deserialize, Serialize};

use crate::types::ManagedServerToolCeiling;

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct SavedRuntimeView {
    pub node_did: String,
    pub label: String,
    pub graphql: Option<String>,
    pub local: bool,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerRepairResult {
    pub repaired: Vec<String>,
    pub outcome: ManagedServerRepairOutcome,
    pub blocker: Option<String>,
    pub saved_runtimes: Vec<SavedRuntimeView>,
    /// This launch retired the state of a local node whose home is gone, so
    /// setup runs again even when remote nodes are saved. The user deleted
    /// that folder, so it is not reported as a repair.
    pub local_node_lost: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "typegen", ts(rename_all = "camelCase"))]
pub enum ManagedServerRepairOutcome {
    NoLocalNode,
    Ready,
    NeedsSetup,
    Blocked,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct DesktopBootstrapSummary {
    pub default_node_home: String,
    pub init_node_name: Option<String>,
    pub init_node_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub init_config_status: Option<InitConfigStatus>,
    pub init_tool_ceiling: Option<String>,
    pub init_tool_root: Option<String>,
    pub desktop_home: String,
    pub diagnostics_hint: String,
    pub node_home_exists: bool,
    pub client_state_exists: bool,
    /// The configured home holds a committed node name but never served or
    /// paired, so setup can offer to continue it or start over.
    pub local_setup_unfinished: bool,
    pub saved_runtimes: Vec<SavedRuntimeView>,
}

#[derive(Debug, Clone, Copy, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "typegen", ts(rename_all = "lowercase"))]
pub enum InitConfigStatus {
    Absent,
    Configured,
    Unreadable,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "typegen", ts(rename_all = "lowercase"))]
pub enum ManagedServerState {
    Disabled,
    Starting,
    Running,
    External,
    Stopped,
    Failed,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerStatus {
    pub state: ManagedServerState,
    pub auto_start: bool,
    pub node_name: Option<String>,
    pub node_did: Option<String>,
    pub graphql: Option<String>,
    pub effective_tool_ceiling: Option<ManagedServerToolCeiling>,
    pub effective_tool_root: Option<String>,
    pub suggested_tool_root: Option<String>,
    pub pairing_ready: bool,
    pub approval_required: bool,
    /// Not a failure: the runtime answers but has not reported ready; it is
    /// waited on without a bound and never restarted for taking long.
    pub runtime_booting: bool,
    pub error: Option<String>,
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub error_code: Option<gents_store::client_error::BridgeErrorCode>,
    /// The local node's folder, once its node stopped because the folder was
    /// deleted; kept until a new setup writes the folder's `init.json`.
    #[cfg_attr(feature = "typegen", ts(optional = nullable))]
    pub deleted_home: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct ManagedServerRootValidation {
    pub canonical_path: String,
}

pub use gents_desktop_core::home_reset::{
    HomeResetDisposition, IncompatibleStoreScope, IncompatibleStoreView, ManagedServerResetResult,
};

/// Where the desktop's local node listens for other devices (Lean
/// `NodeReach`), and the addresses of this computer it may listen on.
#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct NodeReachView {
    /// `None` while the node listens only on this computer.
    pub listen_address: Option<String>,
    pub port: u16,
    pub offered: Vec<OfferedAddressView>,
    /// The address the running node says other devices reach it at, from its
    /// `--advertise-graphql-url`, as when a proxy or port forward fronts it.
    pub advertised_address: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[cfg_attr(feature = "typegen", derive(ts_rs::TS))]
#[serde(rename_all = "camelCase")]
pub struct OfferedAddressView {
    pub address: String,
    pub interface: String,
}
