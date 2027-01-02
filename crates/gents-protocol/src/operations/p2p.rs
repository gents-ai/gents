use serde::{Deserialize, Serialize};

use super::NextCall;
use crate::enrollment::AuthorizationLeaseState;

/// HTTP path on a serving shared-home runtime for account-approved backup
/// recovery (`GET` fetches the backup's proposed term change, `POST` delivers
/// the account-signed certificate).
pub const ACCOUNT_RECOVERY_PATH: &str = "/devices/recovery";

/// HTTP path on a serving runtime for operator-authorized P2P registry
/// self-registration (`PeerRegistry` is `@branchable`, so the runtime commits
/// collection-level history on its own embedded node).
pub const PEER_REGISTRY_REGISTER_PATH: &str = "/p2p/network/register";

/// HTTP path on a serving runtime for operator-authorized P2P registry
/// self-deregistration.
pub const PEER_REGISTRY_DEREGISTER_PATH: &str = "/p2p/network/deregister";

/// Relative subpath under a runtime's API base (e.g. `/api/v0`) for dialing
/// one or more P2P peers.
pub const P2P_CONNECT_SUBPATH: &str = "/p2p/connect";

/// Default HTTP path on a serving runtime for dialing one or more P2P peers.
pub const P2P_CONNECT_PATH: &str = "/api/v0/p2p/connect";

/// All mounted DefraDB HTTP prefixes that route to the P2P peer-connect handler.
pub const P2P_CONNECT_PATHS: [&str; 3] = [
    "/api/v0/p2p/connect",
    "/api/v1/p2p/connect",
    "/api/p2p/connect",
];

/// Returns whether `path` is one of the mounted P2P peer-connect HTTP paths.
pub fn is_p2p_connect_path(path: &str) -> bool {
    P2P_CONNECT_PATHS.contains(&path)
}

/// Structured receipt returned after a surviving backup is recovered with the
/// account key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountRecoveryReceipt {
    pub active: bool,
    pub genesis: String,
    pub holder: String,
    pub term: u64,
    pub cut_height: u64,
    pub cut_block: String,
}

pub const PARTICIPANT_GRANT_PATH: &str = "/enrollment/grant";

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticipantGrantRequest {
    pub node_did: String,
    pub request_id: String,
    pub candidate_did: String,
    pub agents: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ParticipantGrantResponse {
    pub recorded: Vec<String>,
    pub reissued: bool,
}

/// What an enrollment approval admits its member as (Lean
/// `Identity.EnrollmentGrant.Level`). The approver always names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "typescript", derive(ts_rs::TS))]
#[cfg_attr(feature = "typescript", ts(tag = "level", rename_all = "snake_case"))]
#[serde(tag = "level", rename_all = "snake_case", deny_unknown_fields)]
pub enum EnrollmentLevel {
    /// Belong to the Node's network and sync with it, holding no relation on
    /// the Node or an Agent and no node permission.
    Peer,
    /// Use the named Agents in sessions of the member's own, and nothing else
    /// on the Node. Naming none means every enabled Agent the Node may share.
    Participant { agents: Vec<String> },
    /// Administer the Node.
    Operator,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EnrollmentLevelRefusal {
    #[error(
        "approval needs a level: `peer` admits the member to this Node's network to sync and \
         nothing else; `participant` also lets it use this Node's Agents in its own sessions; \
         `operator` lets it administer the Node"
    )]
    Missing,
    #[error("{0:?} is no enrollment level; use `peer`, `participant` or `operator`")]
    Unknown(String),
    #[error("a peer uses no Agent, so naming Agents needs the `participant` level")]
    PeerNamesAgents,
    #[error("an operator may use every Agent, so naming Agents needs the `participant` level")]
    OperatorNamesAgents,
}

impl EnrollmentLevel {
    /// The level a surface names, with the Agents it shares.
    pub fn named(level: Option<&str>, agents: Vec<String>) -> Result<Self, EnrollmentLevelRefusal> {
        match level {
            None => Err(EnrollmentLevelRefusal::Missing),
            Some("peer") if agents.is_empty() => Ok(Self::Peer),
            Some("peer") => Err(EnrollmentLevelRefusal::PeerNamesAgents),
            Some("participant") => Ok(Self::Participant { agents }),
            Some("operator") if agents.is_empty() => Ok(Self::Operator),
            Some("operator") => Err(EnrollmentLevelRefusal::OperatorNamesAgents),
            Some(other) => Err(EnrollmentLevelRefusal::Unknown(other.to_owned())),
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Self::Peer => "peer",
            Self::Participant { .. } => "participant",
            Self::Operator => "operator",
        }
    }
}

/// Lean `PeerOperations.peerOnline`.
pub fn peer_online(reports_online: bool, heartbeat_fresh: bool) -> bool {
    reports_online && heartbeat_fresh
}

/// Lean `PeerOperations.peerRowVisible`.
pub fn peer_row_visible(online: bool, has_online_sibling: bool) -> bool {
    online || !has_online_sibling
}

/// Lean `PeerOperations.pairingReplicating`.
pub fn pairing_replicating(has_addresses: bool, all_addresses_applied: bool) -> bool {
    has_addresses && all_addresses_applied
}

/// Lean `PeerOperations.pairingSubscribed`.
pub fn pairing_subscribed(
    template_pushes: bool,
    replicating: bool,
    has_collections: bool,
    all_collections_applied: bool,
) -> bool {
    if template_pushes {
        replicating
    } else {
        has_collections && all_collections_applied
    }
}

/// Lean `PeerOperations.pairingConnected`.
pub fn pairing_connected(
    has_transport_peers: bool,
    transport_peer_connected: bool,
    own_peer_connected: bool,
) -> bool {
    if has_transport_peers {
        transport_peer_connected
    } else {
        own_peer_connected
    }
}

/// A registered peer with the answers every client shows: whether it is
/// online now and whether this node pairs with it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RegisteredPeer {
    pub peer_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub network_id: String,
    pub templates: Vec<String>,
    pub addresses: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub online: bool,
    pub paired: bool,
}

/// This node's own registry row, as the runtime reports the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryRegistration {
    /// `None` when the runtime reported no P2P peer ID.
    #[serde(default)]
    pub peer_id: Option<String>,
    pub node_did: String,
    #[serde(default)]
    pub listen_addresses: Vec<String>,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub templates: Vec<String>,
    #[serde(default)]
    pub network_id: Option<String>,
}

/// Request payload for deregistering this node's own registry row over the
/// runtime HTTP endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RegistryDeregistration {
    pub peer_id: String,
    #[serde(default)]
    pub node_did: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryRegistered {
    pub peer_id: String,
    pub node_did: String,
    pub display_name: Option<String>,
    pub templates: Vec<String>,
    pub network_id: String,
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegistryDeregistered {
    pub peer_id: String,
    pub removed_count: usize,
}

/// Lean `PeerOperations.RegistryRefusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryRefusal {
    PeerIdUnknown,
    UnknownTemplate,
}

/// Lean `PeerOperations.RegistryRecovery`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RegistryRecovery {
    Status,
    ListTemplates,
}

impl RegistryRefusal {
    /// Lean `PeerOperations.RegistryRefusal.recovery`.
    pub fn recovery(self) -> RegistryRecovery {
        match self {
            Self::PeerIdUnknown => RegistryRecovery::Status,
            Self::UnknownTemplate => RegistryRecovery::ListTemplates,
        }
    }
}

impl RegistryRecovery {
    pub fn next_call(self) -> NextCall {
        match self {
            Self::Status => NextCall::Inspect { resource: "p2p" },
            Self::ListTemplates => NextCall::List {
                resource: "p2p-template",
            },
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("the runtime reported no P2P peer ID; it is stopped or runs with P2P off")]
    PeerIdUnknown,
    #[error("template {0:?} is not one this node can offer")]
    UnknownTemplate(String),
    /// Another owner's failure (the store, ACP), unchanged.
    #[error(transparent)]
    Passthrough(crate::error_chain::PassedThrough),
}

impl RegistryError {
    pub fn refusal(&self) -> Option<RegistryRefusal> {
        match self {
            Self::PeerIdUnknown => Some(RegistryRefusal::PeerIdUnknown),
            Self::UnknownTemplate(_) => Some(RegistryRefusal::UnknownTemplate),
            Self::Passthrough(_) => None,
        }
    }

    pub fn recovery(&self) -> NextCall {
        self.refusal()
            .map_or(RegistryRecovery::Status, RegistryRefusal::recovery)
            .next_call()
    }
}

/// Days left on an enrollment-owned route's signed authorization lease.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingLease {
    pub state: AuthorizationLeaseState,
    pub remaining_days: i64,
}

impl PairingLease {
    pub fn needs_renewal(&self) -> bool {
        self.state != AuthorizationLeaseState::Current
    }
}

/// A desired pairing with what the applied observation and the live
/// connections say about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pairing {
    pub peer_id: String,
    pub transport_peer_ids: Vec<String>,
    /// The remote peer's Node DID, resolved from active authorization revisions
    /// or the peer registry.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub peer_did: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_did: Option<String>,
    #[serde(skip)]
    pub actor_did: Option<String>,
    pub collections: Vec<String>,
    pub replicator_addresses: Vec<String>,
    pub profiles: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_collections: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub overlay_profiles: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    /// The signed enrollment generation this route materializes; absent on a
    /// local overlay row.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrollment_authorization_sequence: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enrollment_authorization_expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorization_lease: Option<PairingLease>,
    pub connected: bool,
    pub subscribed: bool,
    pub replicating: bool,
}

/// The pairing observations an operator may grant an Agent reader on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PairingReaderTargets {
    pub desired: Vec<PairingReaderTarget>,
    pub applied: Vec<PairingReaderTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairingReaderTarget {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    #[serde(default)]
    pub peer_id: Option<String>,
    #[serde(default)]
    pub node_did: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_did: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApplicationPairingStatus {
    Active,
    Inactive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApplicationPairing {
    #[serde(rename = "_docID")]
    pub doc_id: String,
    pub peer_id: String,
    #[serde(default)]
    pub node_did: Option<String>,
    #[serde(default)]
    pub actor_did: Option<String>,
    #[serde(default)]
    pub collections: Vec<String>,
    #[serde(default)]
    pub template: Option<String>,
    #[serde(default)]
    pub enrollment_member_did: Option<String>,
    #[serde(default)]
    pub enrollment_sequence: Option<i64>,
    #[serde(default)]
    pub enrollment_network_id: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    pub status: ApplicationPairingStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inactive_detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ApplicationPairingRemoved {
    pub peer_id: String,
    pub removed: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplicationPairingError {
    #[error("an application pairing status is malformed")]
    Malformed(#[source] serde_json::Error),
    #[error(transparent)]
    Passthrough(crate::error_chain::PassedThrough),
}
