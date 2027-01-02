use serde::{Deserialize, Serialize};

use crate::enrollment::AuthorizationLeaseState;

/// HTTP path on a serving shared-home runtime for account-approved backup
/// recovery (`GET` fetches the backup's proposed term change, `POST` delivers
/// the account-signed certificate).
pub const ACCOUNT_RECOVERY_PATH: &str = "/devices/recovery";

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

/// What an enrollment approval admits its member as (Lean
/// `Identity.EnrollmentGrant.Level`). The approver always names it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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

/// Lean `PeerOperations.pairingReplicating`.
pub fn pairing_replicating(admitted: bool, carries_collections: bool) -> bool {
    admitted && carries_collections
}

/// One approved enrollment, as the operator `Members` query reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrolledMember {
    pub request_id: String,
    pub network_id: String,
    pub candidate_did: String,
    pub candidate_peer: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_listen: Option<String>,
    pub candidate_ticket: String,
    pub profile: String,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
    /// Whether the member's route receipt records that this node's transport
    /// admitted and reached it.
    pub admitted: bool,
}

/// The operator `Members` answer: the approved enrollments whose lease is
/// fresh, and the ones whose lease expired without a renewal, which authorize
/// nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrollmentMembers {
    pub members: Vec<EnrolledMember>,
    pub expired: Vec<EnrolledMember>,
}

/// An enrolled peer with whether the transport holds a session with it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct NetworkPeer {
    pub peer_id: String,
    pub node_did: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    pub network_id: String,
    pub addresses: Vec<String>,
    pub online: bool,
    pub admitted: bool,
}

/// Days left on a member's signed authorization lease.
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

/// An enrolled peer's transport admission with what this node replicates to
/// it now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Pairing {
    pub peer_id: String,
    pub peer_did: String,
    pub network_id: String,
    pub profile: String,
    /// The application collections the live replicator toward the peer carries.
    pub collections: Vec<String>,
    pub authorization_sequence: u64,
    pub authorization_expires_at: String,
    pub authorization_lease: PairingLease,
    pub admitted: bool,
    pub connected: bool,
    pub replicating: bool,
}
