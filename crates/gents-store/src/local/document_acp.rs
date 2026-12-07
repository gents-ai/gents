use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use gents_protocol::delegation_audience::{DelegationAudience, ReportedDelegationAudience};
use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use serde::{Deserialize, Serialize};

use crate::identity::NodeIdentity;
use crate::local::home::{StoredInitConfig, SECURE_ENCLAVE_IDENTITY_BACKEND};
use crate::local::store_key::StoreKey;

#[cfg(feature = "vera")]
pub mod device_transport;
#[cfg(feature = "vera")]
mod embedded_vera;
mod enrollment;
mod external_vera;
#[cfg(feature = "vera")]
pub mod host_switching;
mod http_edge;
#[cfg(feature = "vera")]
pub mod live_pairing;
#[cfg(feature = "vera")]
mod promoted_start;
#[cfg(feature = "vera")]
pub mod sealed_bulletin;
#[cfg(feature = "vera")]
mod transport_pin;
#[cfg(feature = "vera")]
pub use transport_pin::{
    export_retired_transport_proof, install_transport_pin, prepare_transport_pin,
};
#[cfg(feature = "vera")]
mod transport_staging;
#[cfg(feature = "vera")]
pub use transport_staging::{stage_backup_validator_transport_key, StagedValidatorTransportKey};
#[cfg(feature = "vera")]
mod voter_staging;
#[cfg(feature = "vera")]
pub use voter_staging::{install_backup_device_proof, stage_backup_voter_key};
#[cfg(test)]
mod tests;

pub use enrollment::{
    enrollment, enrollment_root, ensure_enrollment, EnrollmentAnswer, EnrollmentRequest,
    EnrollmentRoot,
};
pub use external_vera::{
    normalize_rpc_urls, parse_rpc_url, select_healthy_rpc_url, select_healthy_rpc_url_with_timeout,
    validate_chain_id, validate_consensus_key, SelectedRpcEndpoint, VeraNodeStatus,
    CONSENSUS_KEY_BYTES, DEFAULT_RPC_PROBE_TIMEOUT, MAX_NODE_STATUS_RESPONSE_BYTES,
};
pub use http_edge::HttpEdge;

const VERA_DIR_NAME: &str = "vera";
const NODE_DIR_NAME: &str = "node";
const DEPLOYMENT_RECORD: &str = ".gents-embedded-vera-deployment";

/// Checkpoint pins carried in operator-provisioned trust or a follower anchor.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraFinalityCheckpoint {
    pub activation_commitment: [u8; 32],
    pub activation_epoch: NonZeroU64,
    pub epoch_length: NonZeroU64,
    pub required_through: NonZeroU64,
}

impl VeraFinalityCheckpoint {
    fn validate(&self) -> Result<()> {
        if self.required_through < self.activation_epoch {
            return Err(DocumentAcpError::InvalidClusterTrust {
                reason: "required ML-DSA epoch precedes activation".into(),
            });
        }
        if self
            .required_through
            .get()
            .checked_mul(self.epoch_length.get())
            .is_none()
        {
            return Err(DocumentAcpError::InvalidClusterTrust {
                reason: "required ML-DSA epoch exceeds the block height range".into(),
            });
        }
        Ok(())
    }
}

/// The genesis and checkpoint pins provisioned together for an external host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraClusterTransition {
    pub genesis_id: [u8; 32],
    pub checkpoint: VeraFinalityCheckpoint,
}

/// Independently provisioned identity of a shared Vera deployment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraDeploymentAnchor {
    pub host_node: String,
    pub group: String,
    pub account: identity::Did,
    pub deployment: u64,
    pub consensus_key: String,
    pub genesis_id: [u8; 32],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finality_transition: Option<VeraFinalityCheckpoint>,
    /// External standalone Vera JSON-RPC endpoints exported by an `ExternalHost`.
    /// Omitted for embedded hosts reached through a local forwarded loopback port.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rpc_urls: Vec<String>,
}

impl VeraDeploymentAnchor {
    pub fn validate(&self) -> Result<()> {
        validate_chain_id(self.deployment)?;
        validate_consensus_key(&self.consensus_key)?;
        if let Some(checkpoint) = &self.finality_transition {
            checkpoint.validate()?;
        }
        if !self.rpc_urls.is_empty() {
            normalize_rpc_urls(&self.rpc_urls)?;
        }
        Ok(())
    }

    pub fn into_validated(mut self) -> Result<Self> {
        validate_chain_id(self.deployment)?;
        self.consensus_key = validate_consensus_key(&self.consensus_key)?;
        if let Some(checkpoint) = &self.finality_transition {
            checkpoint.validate()?;
        }
        if !self.rpc_urls.is_empty() {
            self.rpc_urls = normalize_rpc_urls(&self.rpc_urls)?;
        }
        Ok(self)
    }
}

/// Independently provisioned trust root for an external standalone Vera cluster.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraClusterTrust {
    pub chain_id: u64,
    pub consensus_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finality_transition: Option<VeraClusterTransition>,
}

impl VeraClusterTrust {
    pub fn validate(&self) -> Result<()> {
        validate_chain_id(self.chain_id)?;
        validate_consensus_key(&self.consensus_key)?;
        if let Some(transition) = &self.finality_transition {
            transition.checkpoint.validate()?;
        }
        Ok(())
    }

    pub fn into_validated(mut self) -> Result<Self> {
        validate_chain_id(self.chain_id)?;
        self.consensus_key = validate_consensus_key(&self.consensus_key)?;
        if let Some(transition) = &self.finality_transition {
            transition.checkpoint.validate()?;
        }
        Ok(self)
    }
}

/// How a fresh home reaches its Vera deployment. A shared RPC route for
/// embedded Vera terminates on loopback; external standalone Vera clusters
/// accept one or more private/Tailscale RPC URLs for health-checked failover.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase", deny_unknown_fields)]
pub enum VeraConnection {
    Solo {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sealed_bulletin: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hybrid_transport: bool,
    },
    Host {
        account: identity::Did,
        port: std::num::NonZeroU16,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        peer_port: Option<std::num::NonZeroU16>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sealed_bulletin: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hybrid_transport: bool,
    },
    Follower {
        port: std::num::NonZeroU16,
        anchor: VeraDeploymentAnchor,
        device_registration: Option<serde_json::Value>,
    },
    EmbeddedBackup {
        anchor: VeraDeploymentAnchor,
        backup: Box<VeraBackup>,
        device_registration: serde_json::Value,
        /// Local RPC listener available when this device takes over.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        rpc_listen: Option<std::net::SocketAddr>,
    },
    ExternalHost {
        #[serde(
            alias = "rpc_url",
            deserialize_with = "external_vera::deserialize_rpc_urls"
        )]
        rpc_urls: Vec<String>,
        account: identity::Did,
        deployment: u64,
        consensus_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finality_transition: Option<VeraClusterTransition>,
    },
    ExternalFollower {
        #[serde(
            alias = "rpc_url",
            deserialize_with = "external_vera::deserialize_rpc_urls"
        )]
        rpc_urls: Vec<String>,
        anchor: VeraDeploymentAnchor,
        device_registration: Option<serde_json::Value>,
    },
}

/// Public information returned by the shared home's pairing exchange.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraBackup {
    pub record: Vec<u8>,
    pub active: std::net::SocketAddr,
    pub listen: std::net::SocketAddr,
    pub peers: Vec<VeraBackupPeer>,
    pub proof_rpc: String,
    pub device: [u8; 32],
    pub admission: u64,
    pub evidence: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VeraBackupPeer {
    pub key: [u8; 32],
    pub address: std::net::SocketAddr,
}

impl VeraBackup {
    fn validate(&self, anchor: &VeraDeploymentAnchor) -> Result<()> {
        anchor.validate()?;
        parse_rpc_url(&self.proof_rpc)?;
        if self.record.is_empty()
            || !self.evidence.is_object()
            || self.active.port() == 0
            || self.active.ip().is_unspecified()
            || self
                .peers
                .iter()
                .any(|peer| peer.address.port() == 0 || peer.address.ip().is_unspecified())
        {
            return Err(DocumentAcpError::BackupRecord);
        }
        Ok(())
    }
}

/// Validate a locally selected listener before storing it in the home.
pub fn validate_takeover_rpc(address: std::net::SocketAddr) -> Result<()> {
    let ip = address.ip();
    if address.port() == 0
        || ip.is_unspecified()
        || ip.is_multicast()
        || ip == std::net::Ipv4Addr::BROADCAST
        || matches!(address, std::net::SocketAddr::V6(address) if address.scope_id() != 0 || address.flowinfo() != 0)
    {
        return Err(DocumentAcpError::TakeoverRpcAddress(address));
    }
    Ok(())
}

impl Default for VeraConnection {
    fn default() -> Self {
        Self::Solo {
            sealed_bulletin: false,
            hybrid_transport: false,
        }
    }
}

impl VeraConnection {
    pub fn is_external(&self) -> bool {
        matches!(
            self,
            Self::ExternalHost { .. } | Self::ExternalFollower { .. }
        )
    }

    pub fn is_host(&self) -> bool {
        matches!(self, Self::Host { .. } | Self::ExternalHost { .. })
    }

    pub fn is_follower(&self) -> bool {
        matches!(
            self,
            Self::Follower { .. } | Self::ExternalFollower { .. } | Self::EmbeddedBackup { .. }
        )
    }

    pub fn shared_account(&self) -> Option<&identity::Did> {
        match self {
            Self::Host { account, .. } | Self::ExternalHost { account, .. } => Some(account),
            Self::Follower { anchor, .. }
            | Self::ExternalFollower { anchor, .. }
            | Self::EmbeddedBackup { anchor, .. } => Some(&anchor.account),
            Self::Solo { .. } => None,
        }
    }

    pub fn rpc_urls(&self) -> Option<&[String]> {
        match self {
            Self::ExternalHost { rpc_urls, .. } | Self::ExternalFollower { rpc_urls, .. } => {
                Some(rpc_urls)
            }
            Self::Solo { .. }
            | Self::Host { .. }
            | Self::Follower { .. }
            | Self::EmbeddedBackup { .. } => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Solo { .. } | Self::Host { .. } => Ok(()),
            Self::Follower { anchor, .. } => anchor.validate(),
            Self::EmbeddedBackup {
                anchor,
                backup,
                rpc_listen,
                ..
            } => {
                if let Some(address) = rpc_listen {
                    validate_takeover_rpc(*address)?;
                    if *address == backup.listen {
                        return Err(DocumentAcpError::TakeoverRpcAddress(*address));
                    }
                }
                backup.validate(anchor)
            }
            Self::ExternalHost {
                rpc_urls,
                deployment,
                consensus_key,
                finality_transition,
                ..
            } => {
                normalize_rpc_urls(rpc_urls)?;
                validate_chain_id(*deployment)?;
                validate_consensus_key(consensus_key)?;
                if let Some(transition) = finality_transition {
                    transition.checkpoint.validate()?;
                }
                Ok(())
            }
            Self::ExternalFollower {
                rpc_urls, anchor, ..
            } => {
                normalize_rpc_urls(rpc_urls)?;
                anchor.validate()?;
                Ok(())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Deployment {
    consensus_key: String,
    #[serde(default)]
    pub(super) connection: VeraConnection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(super) transport: Option<crate::schema::catalog::SharedTransportHome>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DocumentAcp {
    #[default]
    Local,
    Vera,
}

impl DocumentAcp {
    pub fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }
}

impl std::fmt::Display for DocumentAcp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Local => "local",
            Self::Vera => "vera",
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DocumentAcpError {
    #[error("this home cannot be changed to work differently; set up a new home instead")]
    Switch {
        recorded: DocumentAcp,
        requested: DocumentAcp,
    },
    #[error("sharing a Vera deployment requires a Vera home")]
    ShareRequiresVera,
    #[error("sealed bulletin requires a fresh embedded Vera home")]
    SealedBulletinRequiresVera,
    #[error("hybrid transport requires a fresh embedded Vera home")]
    HybridTransportRequiresVera,
    #[error("invalid Vera backup record or peer settings")]
    BackupRecord,
    #[error("Vera takeover RPC address {0} must be a separate, concrete unicast listener")]
    TakeoverRpcAddress(std::net::SocketAddr),
    #[cfg(feature = "vera")]
    #[error("could not verify the Vera backup's finality checkpoint: {reason}")]
    BackupFinality { reason: String },
    #[cfg(feature = "vera")]
    #[error("opening the home device's Vera backup credentials")]
    BackupCredentials(#[source] device_transport::DeviceTransportError),
    #[cfg(feature = "vera")]
    #[error("opening the backup's staged Vera validator transport key")]
    BackupValidatorTransport(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[cfg(feature = "vera")]
    #[error("opening the original host's Vera switching mode")]
    HostSwitching(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[cfg(feature = "vera")]
    #[error("recovering the promoted Vera device from its recorded term")]
    PromotedRecovery(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[cfg(feature = "vera")]
    #[error("the Vera admission does not register this Node for the shared account")]
    BackupRegistration(#[source] Box<crate::config_client::ConfigClientError>),
    #[error("this version of Gents cannot open this home; update Gents on this device")]
    Unavailable,
    #[error(
        "this home cannot be kept with a Secure Enclave device key; set it up with a file or \
         keychain key instead"
    )]
    NodeKeyCannotSign { node: String },
    #[error("make this change from the Gents app or CLI on your own device")]
    HeldUserKey,
    #[error(
        "this version of Gents cannot connect to this home; update Gents on this device and try \
         again"
    )]
    DelegationRequired,
    /// No account group is available to authorize transport publication.
    #[error(
        "peer networking is not available on this home yet, so it cannot be shared with other \
         devices"
    )]
    TransportGrantsAwaitProvider,
    #[error("could not verify this runtime's transport device membership")]
    TransportMembership(#[source] acp::Error),
    #[error(
        "this home was created by another version of Gents or with another device key; open it \
         with the Gents version and key that created it"
    )]
    DeploymentDiffers { what: &'static str },
    #[error(
        "part of this home is missing ({}); nothing was created in its place. Restore the home \
         from a backup",
        path.display()
    )]
    DeploymentMissing { path: PathBuf },
    #[error(
        "part of this home ({}) belongs to another home; restore it from a backup of this home",
        path.display()
    )]
    DeploymentReplaced { path: PathBuf },
    #[error("reading this home's record {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("inspecting {}", path.display())]
    Inspect {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid Vera RPC URL {url:?}: {reason}")]
    InvalidRpcUrl { url: String, reason: String },
    #[error("external Vera connection requires at least one --vera-rpc-url")]
    EmptyRpcUrls,
    #[error("invalid Vera cluster trust: {reason}")]
    InvalidClusterTrust { reason: String },
    #[error("no healthy external Vera RPC endpoint available: {details}")]
    ExternalEndpointUnavailable { details: String },
}

impl DocumentAcpError {
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }

    pub(crate) fn refusal(&self) -> Option<IncompatibleStoreKind> {
        match self {
            #[cfg(feature = "vera")]
            Self::BackupCredentials(_)
            | Self::BackupValidatorTransport(_)
            | Self::BackupRegistration(_)
            | Self::BackupFinality { .. }
            | Self::HostSwitching(_)
            | Self::PromotedRecovery(_) => None,
            Self::DeploymentDiffers { .. } => Some(IncompatibleStoreKind::OtherVersionSchema),
            Self::DeploymentMissing { .. }
            | Self::DeploymentReplaced { .. }
            | Self::Record { .. } => Some(IncompatibleStoreKind::UnsupportedOrCorrupt),
            Self::ShareRequiresVera
            | Self::SealedBulletinRequiresVera
            | Self::HybridTransportRequiresVera
            | Self::BackupRecord
            | Self::TakeoverRpcAddress(_)
            | Self::Switch { .. }
            | Self::Unavailable
            | Self::NodeKeyCannotSign { .. }
            | Self::HeldUserKey
            | Self::DelegationRequired
            | Self::TransportMembership(_)
            | Self::TransportGrantsAwaitProvider
            | Self::Inspect { .. }
            | Self::InvalidRpcUrl { .. }
            | Self::EmptyRpcUrls
            | Self::InvalidClusterTrust { .. }
            | Self::ExternalEndpointUnavailable { .. } => None,
        }
    }
}

type Result<T> = std::result::Result<T, DocumentAcpError>;

/// What a runtime's public status reports of its delegation audience
/// (`Identity.UserDelegation.statusReports`).
pub fn status_reports(
    provider: DocumentAcp,
    audience: Option<DelegationAudience>,
) -> ReportedDelegationAudience {
    match (provider, audience) {
        (DocumentAcp::Local, _) => ReportedDelegationAudience::Absent,
        (DocumentAcp::Vera, Some(audience)) => ReportedDelegationAudience::Named(audience),
        (DocumentAcp::Vera, None) => ReportedDelegationAudience::Unavailable,
    }
}

/// Whether the runtime may sign a pack's effects with a User key kept in its
/// home (`Identity.UserDelegation.runtimeSignsWithHeldUserKey`).
pub fn runtime_signs_with_held_user_key(provider: DocumentAcp) -> Result<()> {
    match provider {
        DocumentAcp::Local => Ok(()),
        DocumentAcp::Vera => Err(DocumentAcpError::HeldUserKey),
    }
}

/// Stage the device-local signing key and return its proof of possession.
/// A device that follows an external Vera deployment can send this proof
/// to its operators for enrollment.
#[cfg(feature = "vera")]
pub async fn stage_node_hybrid_worker(
    node: &defra_node::Node,
) -> vera::Result<vera_modules::vera::command_keys::CommandKeyChange> {
    let acp = node
        .vera_acp()
        .ok_or_else(|| vera::ProviderError::Unsupported("this home does not use Vera".into()))?;
    acp.stage_hybrid_worker().await
}

/// Stage the device-local Vera worker key and prepare its enrollment for
/// operator approval on this home's embedded deployment. Restart after the
/// signed request is finalized.
#[cfg(feature = "vera")]
pub async fn prepare_node_hybrid_enrollment(
    node: &defra_node::Node,
    expires_at: u64,
) -> vera_embedded::Result<vera_embedded::AdministrativeRequest> {
    let hosted = node
        .embedded_vera()
        .ok_or_else(|| vera::ProviderError::Unsupported("this home does not host Vera".into()))?;
    let change = stage_node_hybrid_worker(node).await?;
    hosted.hybrid_enrollment_request(change, expires_at).await
}

/// Stage a replacement in the device's protected keyring. Keep the change
/// for exact submission retries until Vera certifies its generation.
#[cfg(feature = "vera")]
pub async fn stage_node_hybrid_worker_rotation(
    node: &defra_node::Node,
    expected_generation: std::num::NonZeroU64,
) -> vera::Result<vera_modules::vera::command_keys::CommandKeyChange> {
    let acp = node
        .vera_acp()
        .ok_or_else(|| vera::ProviderError::Unsupported("this home does not use Vera".into()))?;
    acp.stage_hybrid_worker_rotation(expected_generation).await
}

/// Certify the staged key under the current worker generation. Restart the
/// home after this completes to activate the replacement.
#[cfg(feature = "vera")]
pub async fn rotate_node_hybrid_worker(
    node: &defra_node::Node,
    change: &vera_modules::vera::command_keys::CommandKeyChange,
) -> vera::Result<()> {
    let acp = node
        .vera_acp()
        .ok_or_else(|| vera::ProviderError::Unsupported("this home does not use Vera".into()))?;
    acp.rotate_hybrid_worker(change).await
}

/// The provider's time `node`'s Vera access control reports, in Unix
/// seconds, which a client mints its delegations at
/// (`Identity.UserDelegation.issueAt`); none for a node that decides access in
/// its own store or whose provider has verified no block.
pub fn node_provider_time(node: &defra_node::Node) -> Option<u64> {
    #[cfg(feature = "vera")]
    {
        embedded_vera::provider_time(node)
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = node;
        None
    }
}

/// The worker and deployment `node`'s Vera access control acts under a
/// delegation for; none for a node that decides access in its own store.
pub fn node_delegation_audience(node: &defra_node::Node) -> Option<DelegationAudience> {
    #[cfg(feature = "vera")]
    {
        embedded_vera::delegation_audience(node)
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = node;
        None
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Publication {
    Proceeds,
    AwaitsTransportGrants,
}

/// Whether the runtime publishes peer records as its Node
/// (`Identity.NodePublication.publication`).
pub fn publication(provider: DocumentAcp) -> Publication {
    publication_with_admission(provider, false)
}

fn publication_with_admission(provider: DocumentAcp, admitted: bool) -> Publication {
    match provider {
        DocumentAcp::Local => Publication::Proceeds,
        DocumentAcp::Vera if admitted => Publication::Proceeds,
        DocumentAcp::Vera => Publication::AwaitsTransportGrants,
    }
}

/// Recheck the configured account's membership at a certified revision before publishing.
pub async fn node_publication(node: &defra_node::Node) -> Result<Publication> {
    let Some(group) = crate::node_extension::attached::<
        crate::config_client::transport_replica::TransportReplica,
    >(node) else {
        return Ok(publication(provider_of(node)));
    };
    let admitted = group
        .check_receiver(node)
        .await
        .map_err(DocumentAcpError::TransportMembership)?;
    Ok(publication_with_admission(provider_of(node), admitted))
}

/// The registered parent used when this device originates a transport record.
pub fn transport_publisher_node(node: &defra_node::Node) -> Result<Option<String>> {
    if node_policy_ids(node) != gents_protocol::schemas::HomePolicyIds::embedded_vera_transport_v2()
    {
        return Ok(None);
    }
    let scope =
        crate::node_extension::attached::<crate::schema::catalog::SharedTransportHome>(node)
            .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    Ok(Some(scope.device_node.clone()))
}

pub async fn ensure_node_publication(node: &defra_node::Node) -> Result<()> {
    match node_publication(node).await? {
        Publication::Proceeds => Ok(()),
        Publication::AwaitsTransportGrants => Err(DocumentAcpError::TransportGrantsAwaitProvider),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigurationGrantRoute {
    Direct,
    OwnerStaged,
}

/// How a configuration actor changes a relation only the document's owner
/// manages (`Identity.OwnerStaged.configurationGrantRoute`).
pub fn configuration_grant_route(
    provider: DocumentAcp,
    actor_owns: bool,
) -> ConfigurationGrantRoute {
    match (provider, actor_owns) {
        (DocumentAcp::Local, _) | (DocumentAcp::Vera, true) => ConfigurationGrantRoute::Direct,
        (DocumentAcp::Vera, false) => ConfigurationGrantRoute::OwnerStaged,
    }
}

/// The runtime's periodic writes of its own peer records.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Periodic {
    RegistryHeartbeat,
    EndpointHeartbeat,
    Directory,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeriodicLoop {
    Beats,
    Idle,
}

/// What a periodic peer publication's loop does on a home whose document
/// access control runs on `provider` (`Identity.NodePublication.periodic`).
pub fn periodic(provider: DocumentAcp, _: Periodic) -> PeriodicLoop {
    match publication(provider) {
        Publication::Proceeds => PeriodicLoop::Beats,
        Publication::AwaitsTransportGrants => PeriodicLoop::Idle,
    }
}

/// Whether a watcher on a home whose document access control runs on
/// `provider` also waits for access changes (`AccessWake.listens`).
pub fn access_wakes(provider: DocumentAcp) -> bool {
    match provider {
        DocumentAcp::Local => false,
        DocumentAcp::Vera => true,
    }
}

/// [`periodic`] for `node`, whose provider is fixed while it runs.
pub fn node_periodic(node: &defra_node::Node, publication: Periodic) -> PeriodicLoop {
    if crate::node_extension::attached::<crate::config_client::transport_replica::TransportReplica>(
        node,
    )
    .is_some()
    {
        PeriodicLoop::Beats
    } else {
        periodic(provider_of(node), publication)
    }
}

/// `DocumentAcpChoice.PolicyIds`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PolicyIds {
    Counter,
    Seeded,
}

/// `DocumentAcpChoice.policyIds`.
pub fn policy_ids(provider: DocumentAcp) -> PolicyIds {
    match provider {
        DocumentAcp::Local => PolicyIds::Counter,
        DocumentAcp::Vera => PolicyIds::Seeded,
    }
}

/// The IDs a home on `provider` names its built-in policies by.
pub fn home_policy_ids(provider: DocumentAcp) -> &'static gents_protocol::schemas::HomePolicyIds {
    match policy_ids(provider) {
        PolicyIds::Counter => gents_protocol::schemas::HomePolicyIds::node_store(),
        PolicyIds::Seeded => gents_protocol::schemas::HomePolicyIds::embedded_vera(),
    }
}

pub(crate) struct BoundPolicyIds(pub(crate) &'static gents_protocol::schemas::HomePolicyIds);

impl BoundPolicyIds {
    pub(crate) fn ids(&self) -> &'static gents_protocol::schemas::HomePolicyIds {
        self.0
    }
}

/// The policy IDs selected when the home was opened.
pub fn node_policy_ids(node: &defra_node::Node) -> &'static gents_protocol::schemas::HomePolicyIds {
    crate::node_extension::attached::<BoundPolicyIds>(node)
        .map_or_else(|| home_policy_ids(provider_of(node)), |bound| bound.ids())
}

/// Where `node` decides document access.
pub fn provider_of(node: &defra_node::Node) -> DocumentAcp {
    #[cfg(any(test, feature = "vera"))]
    {
        if node.vera_acp().is_some() {
            return DocumentAcp::Vera;
        }
    }
    let _ = node;
    DocumentAcp::Local
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presented {
    IdentityToken,
    Delegation,
}

/// What the runtime does with an authenticated request at its HTTP edge
/// (`Identity.UserDelegation.edge`): `Err` refuses it.
pub fn edge(
    provider: DocumentAcp,
    caller: crate::config_client::user_write::Author,
    presented: Presented,
) -> Result<()> {
    use crate::config_client::user_write::Author;
    match (provider, caller, presented) {
        (DocumentAcp::Vera, Author::User, Presented::IdentityToken) => {
            Err(DocumentAcpError::DelegationRequired)
        }
        _ => Ok(()),
    }
}

pub(crate) fn refused(error: &defra_node::Error) -> Option<DocumentAcpError> {
    #[cfg(feature = "vera")]
    {
        embedded_vera::deployment_differs(error)
            .map(|what| DocumentAcpError::DeploymentDiffers { what })
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = error;
        None
    }
}

pub(crate) fn vera_dir(data: &Path) -> PathBuf {
    data.join(VERA_DIR_NAME)
}

fn node_dir(data: &Path) -> PathBuf {
    vera_dir(data).join(NODE_DIR_NAME)
}

pub(super) fn recorded_deployment(data: &Path) -> Result<Option<Deployment>> {
    let path = data.join(DEPLOYMENT_RECORD);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(DocumentAcpError::Inspect { path, source }),
    };
    serde_json::from_slice(&bytes)
        .map(Some)
        .map_err(|source| DocumentAcpError::Record { path, source })
}

pub(super) fn recorded_connection(data: &Path) -> Result<Option<VeraConnection>> {
    Ok(recorded_deployment(data)?.map(|deployment| deployment.connection))
}

pub fn recorded_policy_ids(data: &Path) -> Result<&'static gents_protocol::schemas::HomePolicyIds> {
    Ok(policy_ids_for_connection(
        recorded_connection(data)?.as_ref(),
    ))
}

pub(super) fn policy_ids_for_connection(
    connection: Option<&VeraConnection>,
) -> &'static gents_protocol::schemas::HomePolicyIds {
    use gents_protocol::schemas::HomePolicyIds;
    match connection {
        None => HomePolicyIds::node_store(),
        Some(VeraConnection::Solo { .. }) => HomePolicyIds::embedded_vera(),
        Some(
            VeraConnection::Host { .. }
            | VeraConnection::Follower { .. }
            | VeraConnection::EmbeddedBackup { .. }
            | VeraConnection::ExternalHost { .. }
            | VeraConnection::ExternalFollower { .. },
        ) => HomePolicyIds::embedded_vera_transport_v2(),
    }
}

/// The provider the store at `data` was created with.
pub(crate) fn recorded(data: &Path) -> Result<DocumentAcp> {
    Ok(match recorded_deployment(data)? {
        Some(_) => DocumentAcp::Vera,
        None => DocumentAcp::Local,
    })
}

pub(crate) fn created(
    node: &defra_node::Node,
    requested: DocumentAcp,
    connection: &VeraConnection,
) -> Result<Option<Deployment>> {
    match requested {
        DocumentAcp::Local => Ok(None),
        DocumentAcp::Vera => started(node, connection)
            .map(Some)
            .ok_or(DocumentAcpError::Unavailable),
    }
}

/// The caller writes the store's lineage marker only after this returns.
pub(crate) fn record(data: &Path, deployment: &Deployment) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(data.join(DEPLOYMENT_RECORD))?;
    file.write_all(&serde_json::to_vec(deployment)?)?;
    file.sync_all()?;
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}

fn started(node: &defra_node::Node, connection: &VeraConnection) -> Option<Deployment> {
    #[cfg(feature = "vera")]
    {
        let hosted = node.embedded_vera_trust();
        let follows = matches!(
            connection,
            VeraConnection::Follower { .. }
                | VeraConnection::ExternalHost { .. }
                | VeraConnection::ExternalFollower { .. }
        );
        let (key, matches) = match connection {
            VeraConnection::EmbeddedBackup { anchor, .. } => {
                let trust = hosted?;
                let hosted_node = node.embedded_vera()?;
                (
                    &anchor.consensus_key,
                    hosted_node.genesis_id() == anchor.genesis_id
                        && trust.chain_id == anchor.deployment
                        && trust.consensus_key == anchor.consensus_key,
                )
            }
            VeraConnection::Follower { anchor, .. }
            | VeraConnection::ExternalFollower { anchor, .. } => {
                use acp::RemotePolicies as _;
                let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
                (
                    &anchor.consensus_key,
                    audience.genesis_id == Some(anchor.genesis_id)
                        && audience.deployment == anchor.deployment,
                )
            }
            VeraConnection::ExternalHost {
                deployment,
                consensus_key,
                ..
            } => {
                use acp::RemotePolicies as _;
                let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
                (
                    consensus_key,
                    audience.genesis_id.is_some() && audience.deployment == *deployment,
                )
            }
            _ => (&hosted?.consensus_key, true),
        };
        accepts_deployment(follows, hosted.is_some(), matches).then(|| Deployment {
            consensus_key: key.clone(),
            connection: connection.clone(),
            transport: None,
        })
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = (node, connection);
        None
    }
}

#[cfg(any(test, feature = "vera"))]
fn accepts_deployment(follows: bool, hosted: bool, same_anchor: bool) -> bool {
    follows != hosted && same_anchor
}

#[cfg(feature = "vera")]
fn ensure_present(data: &Path) -> Result<()> {
    let path = node_dir(data);
    match std::fs::symlink_metadata(&path) {
        Ok(metadata) if metadata.is_dir() => Ok(()),
        Ok(_) => Err(DocumentAcpError::DeploymentMissing { path }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            Err(DocumentAcpError::DeploymentMissing { path })
        }
        Err(source) => Err(DocumentAcpError::Inspect { path, source }),
    }
}

fn ensure_recorded(data: &Path, started: Option<&Deployment>) -> Result<()> {
    if let (Some(started), Some(record)) = (started, recorded_deployment(data)?) {
        if record.consensus_key == started.consensus_key && record.connection == started.connection
        {
            return Ok(());
        }
    }
    Err(DocumentAcpError::DeploymentReplaced {
        path: node_dir(data),
    })
}

/// The caller shuts a refused node down.
pub(crate) fn check_started(
    node: &defra_node::Node,
    data: &Path,
    requested: DocumentAcp,
) -> Result<()> {
    match requested {
        DocumentAcp::Local => Ok(()),
        DocumentAcp::Vera => {
            let deployment =
                recorded_deployment(data)?.ok_or_else(|| DocumentAcpError::DeploymentMissing {
                    path: data.join(DEPLOYMENT_RECORD),
                })?;
            ensure_recorded(data, started(node, &deployment.connection).as_ref())
        }
    }
}

fn signs_for_vera(node: &dyn NodeIdentity) -> bool {
    matches!(
        crypto::parse_did_key(node.did()),
        Ok((crypto::KeyType::Ed25519, _))
    )
}

fn decide(
    recorded: Option<DocumentAcp>,
    requested: DocumentAcp,
    available: bool,
    node_key_signs: bool,
    node: impl FnOnce() -> String,
) -> Result<DocumentAcp> {
    if let Some(recorded) = recorded.filter(|recorded| *recorded != requested) {
        return Err(DocumentAcpError::Switch {
            recorded,
            requested,
        });
    }
    match requested {
        DocumentAcp::Local => Ok(DocumentAcp::Local),
        DocumentAcp::Vera if !available => Err(DocumentAcpError::Unavailable),
        DocumentAcp::Vera if !node_key_signs => {
            Err(DocumentAcpError::NodeKeyCannotSign { node: node() })
        }
        DocumentAcp::Vera => Ok(DocumentAcp::Vera),
    }
}

pub(crate) fn admit(
    data: &Path,
    fresh: bool,
    requested: DocumentAcp,
    node: &dyn NodeIdentity,
    available: bool,
) -> Result<DocumentAcp> {
    let recorded = if fresh { None } else { Some(recorded(data)?) };
    decide(recorded, requested, available, signs_for_vera(node), || {
        format!("node identity {}", node.did())
    })
}

/// [`admit`] for a home's choice as its init config records it, before
/// anything is written or a node is built.
fn enter(
    recorded: Option<DocumentAcp>,
    requested: DocumentAcp,
    available: bool,
    node_key_signs: bool,
) -> Result<DocumentAcp> {
    decide(recorded, requested, available, node_key_signs, || {
        "a Secure Enclave node identity".to_owned()
    })
}

pub fn ensure_admissible(
    recorded: Option<DocumentAcp>,
    requested: DocumentAcp,
    secure_enclave_node_key: bool,
) -> Result<()> {
    enter(
        recorded,
        requested,
        cfg!(feature = "vera"),
        !secure_enclave_node_key,
    )
    .map(|_| ())
}

pub fn ensure_home_opens<ToolPackage, ToolCeiling>(
    config: &StoredInitConfig<ToolPackage, ToolCeiling>,
) -> Result<()> {
    ensure_admissible(
        Some(config.document_acp),
        config.document_acp,
        config.identity_backend.as_deref().map(str::trim) == Some(SECURE_ENCLAVE_IDENTITY_BACKEND),
    )
}

pub async fn configure(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder> {
    apply(builder, data, key, Open::Serve, requested, node).await
}

pub(crate) async fn configure_preflight(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder> {
    apply(builder, data, key, Open::Preflight, requested, node).await
}

enum Open<'a> {
    Fresh(&'a VeraConnection),
    Preflight,
    Serve,
}

pub(crate) async fn configure_fresh(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    connection: &VeraConnection,
) -> Result<defra_node::NodeBuilder> {
    apply(builder, data, key, Open::Fresh(connection), requested, node).await
}

/// Verify staged credentials before reserving a fresh home for initialization.
#[cfg(feature = "vera")]
pub async fn validate_staged_backup(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    connection: &VeraConnection,
) -> Result<()> {
    connection.validate()?;
    let VeraConnection::EmbeddedBackup {
        anchor,
        backup,
        device_registration,
        ..
    } = connection
    else {
        return Err(DocumentAcpError::BackupRecord);
    };
    let device = identity::Did::new(node.did()).map_err(|_| DocumentAcpError::BackupRecord)?;
    crate::config_client::verified_publisher_node(
        device_registration.clone(),
        &device,
        &anchor.account,
    )
    .map_err(|error| DocumentAcpError::BackupRegistration(Box::new(error)))?;
    embedded_vera::prepare_backup(data, key, node, anchor, backup, false).await?;
    Ok(())
}

async fn apply(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    open: Open<'_>,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder> {
    let available = cfg!(feature = "vera");
    match admit(
        data,
        matches!(open, Open::Fresh(_)),
        requested,
        node.as_ref(),
        available,
    )? {
        DocumentAcp::Local
            if matches!(
                open,
                Open::Fresh(VeraConnection::Solo {
                    sealed_bulletin: true,
                    ..
                })
            ) =>
        {
            Err(DocumentAcpError::SealedBulletinRequiresVera)
        }
        DocumentAcp::Local
            if matches!(
                open,
                Open::Fresh(VeraConnection::Solo {
                    hybrid_transport: true,
                    ..
                })
            ) =>
        {
            Err(DocumentAcpError::HybridTransportRequiresVera)
        }
        DocumentAcp::Local if matches!(open, Open::Fresh(connection) if !matches!(connection, VeraConnection::Solo { .. })) => {
            Err(DocumentAcpError::ShareRequiresVera)
        }
        DocumentAcp::Local => Ok(builder),
        #[cfg(feature = "vera")]
        DocumentAcp::Vera => {
            let recorded;
            let connection = match open {
                Open::Fresh(connection) => connection,
                Open::Preflight | Open::Serve => {
                    recorded = recorded_deployment(data)?.ok_or_else(|| {
                        DocumentAcpError::DeploymentMissing {
                            path: data.join(DEPLOYMENT_RECORD),
                        }
                    })?;
                    &recorded.connection
                }
            };
            connection.validate()?;
            if let VeraConnection::EmbeddedBackup {
                anchor,
                backup,
                rpc_listen,
                ..
            } = connection
            {
                let recorded = !matches!(open, Open::Fresh(_));
                if recorded {
                    ensure_present(data)?;
                    if let Some(config) =
                        promoted_start::prepare(data, key, node, anchor, backup, *rpc_listen)
                            .await
                            .map_err(|error| DocumentAcpError::PromotedRecovery(error.into()))?
                    {
                        return Ok(builder.with_embedded_vera(config));
                    }
                }
                let mut config =
                    embedded_vera::prepare_backup(data, key, node, anchor, backup, recorded)
                        .await?;
                config.rpc_listen = *rpc_listen;
                return Ok(builder.with_embedded_vera(config));
            }
            if let VeraConnection::Follower { anchor, port, .. } = connection {
                return anchor.configure_follower(builder, *port, data, key, node);
            }
            if let VeraConnection::ExternalFollower {
                rpc_urls, anchor, ..
            } = connection
            {
                let selected = select_healthy_rpc_url(rpc_urls, anchor.deployment).await?;
                return embedded_vera::configure_external(
                    builder,
                    embedded_vera::ExternalVeraTarget {
                        rpc_url: &selected.url,
                        consensus_key: &anchor.consensus_key,
                        deployment_id: anchor.deployment,
                        genesis_id: Some(anchor.genesis_id),
                        finality_transition: anchor.finality_transition.as_ref(),
                    },
                    data,
                    key,
                    node,
                );
            }
            if let VeraConnection::ExternalHost {
                rpc_urls,
                deployment,
                consensus_key,
                finality_transition,
                ..
            } = connection
            {
                let selected = select_healthy_rpc_url(rpc_urls, *deployment).await?;
                return embedded_vera::configure_external(
                    builder,
                    embedded_vera::ExternalVeraTarget {
                        rpc_url: &selected.url,
                        consensus_key,
                        deployment_id: *deployment,
                        genesis_id: finality_transition.as_ref().map(|pins| pins.genesis_id),
                        finality_transition: finality_transition
                            .as_ref()
                            .map(|pins| &pins.checkpoint),
                    },
                    data,
                    key,
                    node,
                );
            }
            if !matches!(open, Open::Fresh(_)) {
                ensure_present(data)?;
            }
            let (account, port, peer_port, sealed_bulletin, hybrid_transport) = match connection {
                VeraConnection::Host {
                    account,
                    port,
                    peer_port,
                    sealed_bulletin,
                    hybrid_transport,
                } => (
                    Some(account),
                    matches!(open, Open::Serve).then_some(*port),
                    *peer_port,
                    *sealed_bulletin,
                    *hybrid_transport,
                ),
                VeraConnection::Solo {
                    sealed_bulletin,
                    hybrid_transport,
                } => (None, None, None, *sealed_bulletin, *hybrid_transport),
                _ => unreachable!("external Vera connections are configured above"),
            };
            let transport = if hybrid_transport {
                defra_node::EmbeddedVeraTransport::KeyringValidator {
                    create: matches!(open, Open::Fresh(_)),
                    allow_backups: account.is_some(),
                }
            } else {
                defra_node::EmbeddedVeraTransport::default()
            };
            let mut config = embedded_vera::configuration(
                data,
                port,
                embedded_vera::deployment(node.did(), account, sealed_bulletin),
                transport,
                key,
                node,
            );
            if let Some(peer_port) = peer_port {
                config.listen.set_port(peer_port.get());
            }
            if !matches!(open, Open::Fresh(_)) && account.is_some() {
                config = host_switching::prepare_recorded_host(config, data, key, node.as_ref())
                    .await
                    .map_err(|error| DocumentAcpError::HostSwitching(error.into()))?;
            }
            Ok(builder.with_embedded_vera(config))
        }
        #[cfg(not(feature = "vera"))]
        DocumentAcp::Vera => {
            let _ = key;
            Err(DocumentAcpError::Unavailable)
        }
    }
}
