use std::num::NonZeroU64;
use std::path::{Path, PathBuf};
#[cfg(feature = "embedded-node")]
use std::sync::Arc;

use gents_protocol::delegation_audience::{DelegationAudience, ReportedDelegationAudience};
use gents_protocol::operations::install_repair::IncompatibleStoreKind;
use serde::{Deserialize, Serialize};

#[cfg(feature = "embedded-node")]
use crate::identity::NodeIdentity;
use crate::local::home::{StoredInitConfig, SECURE_ENCLAVE_IDENTITY_BACKEND};
use crate::local::store_key::StoreKey;

#[cfg(feature = "vera")]
pub mod administration;
#[cfg(feature = "vera")]
pub mod device_transport;
#[cfg(feature = "vera")]
pub mod embedded_vera;
mod enrollment;
mod external_vera;
mod home_client;
#[cfg(feature = "vera")]
pub mod host_answer;
#[cfg(feature = "http-server")]
mod http_edge;
mod record;
#[cfg(feature = "vera")]
pub mod sealed_bulletin;
#[cfg(all(test, feature = "embedded-node"))]
mod tests;

#[cfg(feature = "embedded-node")]
pub use enrollment::ensure_enrollment;
pub use enrollment::{
    enrollment, enrollment_root, EnrollmentAnswer, EnrollmentRequest, EnrollmentRoot,
};
pub use external_vera::{
    normalize_rpc_urls, parse_rpc_url, select_healthy_rpc_url, select_healthy_rpc_url_with_timeout,
    validate_chain_id, validate_consensus_key, SelectedRpcEndpoint, VeraNodeStatus,
    CONSENSUS_KEY_BYTES, DEFAULT_RPC_PROBE_TIMEOUT, MAX_NODE_STATUS_RESPONSE_BYTES,
};
pub use home_client::VeraHomeTrust;
#[cfg(feature = "vera")]
pub use host_answer::HostAnswer;
#[cfg(feature = "http-server")]
pub use http_edge::HttpEdge;
pub use record::{
    DevicePart, HomeDevice, PairingGrant, PendingHandover, PendingPairingGrant, PendingSwitch,
    RelayedAddress,
};

const VERA_DIR_NAME: &str = "vera";
const NODE_DIR_NAME: &str = "node";
pub const DEPLOYMENT_RECORD: &str = ".gents-embedded-vera-deployment";

/// Lifecycle hooks for a shared embedded-Vera home whose multi-device
/// reachability and role settlement live above `gents-store`.
#[cfg(feature = "embedded-node")]
pub trait SharedHomeLifecycle: Send + Sync {
    /// Connection a shared home's node starts in, accounting for any pending
    /// role switch recorded in `deployment`.
    fn starting_connection(&self, deployment: &Deployment) -> VeraConnection;

    /// Consensus listener address a shared home's node asks for on open.
    fn listen_address(
        &self,
        deployment: &Deployment,
        own_node: &str,
        ask: ListenAsk,
    ) -> Option<std::net::SocketAddr>;

    /// After a start of the home `deployment` describes asked for the kept
    /// port and was refused its listener: whether its node starts once more on
    /// a port the system picks (`HomeReach.restartsFresh`).
    fn restarts_fresh(&self, deployment: &Deployment, own_node: &str) -> bool;

    /// Before the node of a shared home starts: wait for its kept port when
    /// another program holds it and other devices dial it.
    fn await_port<'a>(
        &'a self,
        data: &'a Path,
        own_node: &'a str,
    ) -> futures::future::BoxFuture<'a, Result<()>>;

    /// After the node of a shared home starts: persist the listener it bound
    /// and watch for active-device address moves.
    fn on_node_started<'a>(
        &'a self,
        data: &'a Path,
        node: &'a Arc<defra_node::Node>,
    ) -> futures::future::BoxFuture<'a, Result<()>>;

    /// After a node start fails with `error`: settle a term refusal against
    /// the recorded role and say whether to retry the start in the settled part.
    fn settle_refused<'a>(
        &'a self,
        data: &'a Path,
        key: &'a StoreKey,
        node: &'a Arc<dyn NodeIdentity>,
        error: &'a defra_node::Error,
    ) -> futures::future::BoxFuture<'a, Result<bool>>;

    /// After a node start succeeds: commit any pending role switch in the
    /// home's record.
    fn settle_started<'a>(&'a self, data: &'a Path) -> futures::future::BoxFuture<'a, Result<()>>;

    /// After a preflight node closes cleanly: if it learned a later term's
    /// holder, settle the home's record to follow that holder before serving.
    fn settle_learned_holder<'a>(
        &'a self,
        data: &'a Path,
        key: &'a StoreKey,
        node: &'a Arc<dyn NodeIdentity>,
    ) -> futures::future::BoxFuture<'a, Result<bool>>;
}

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

/// The port an open of a shared home asks its node's consensus listener for.
#[cfg(feature = "embedded-node")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListenAsk {
    /// The one the home keeps, as its lifecycle decides.
    Kept,
    /// One the system picks: the start before it was refused the kept one.
    Fresh,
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
    #[cfg(feature = "vera")]
    pub fn read_genesis(path: &Path) -> Result<Self> {
        let trust = vera_domain::GenesisTrust::read(path).map_err(|error| {
            DocumentAcpError::InvalidClusterTrust {
                reason: format!("reading genesis at {}: {error}", path.display()),
            }
        })?;
        Self {
            chain_id: trust.chain_id,
            consensus_key: vera_domain::encode_consensus_key(&trust.consensus_key),
            finality_transition: None,
        }
        .into_validated()
    }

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

/// How a fresh home's document access control is shared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "role", rename_all = "lowercase", deny_unknown_fields)]
pub enum VeraConnection {
    /// A home on this device alone. `sealed_bulletin` enables the sealed
    /// bulletin in the deployment's genesis.
    Solo {
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        sealed_bulletin: bool,
    },
    /// Shared by `account`'s devices, of which this one is `device`.
    Shared {
        account: identity::Did,
        device: SharedDevice,
    },
    /// A home of its own that hosts no Vera node: its node verifies against
    /// the embedded home another node hosts and serves at `rpc_url`, whose
    /// chain is `deployment`, under that home's trust root `home`. It joins
    /// no account's devices and names the built-in policies by the IDs a
    /// home on one device does, so its host is seeded as one
    /// (`embedded_vera::deployment` without an account).
    Client {
        rpc_url: String,
        deployment: u64,
        home: VeraHomeTrust,
    },
}

/// The part a device takes in a shared home when it starts. Every device of
/// a shared home runs its own embedded node, unless the home runs on an
/// external Vera cluster: its devices then reach the cluster's validators at
/// one or more private RPC URLs, with health-checked failover, and run no
/// node, so such a home lists no devices, switches between none and keeps no
/// listener.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "part", rename_all = "lowercase", deny_unknown_fields)]
pub enum SharedDevice {
    /// Validates the home under the voter key its node keeps in its own
    /// directory.
    Active,
    /// Follows the active device it reaches at `active`, signing nothing.
    /// Pairing with the active device gives a device this part
    /// (`pair_device`, `FreshBackendStore::initialize_paired`), and so does
    /// a switch that moves the home to another device (`role`). It takes
    /// over under its own voter key once the account enrolled it
    /// (`enroll_voter`); no signing material comes from another device.
    Backup { active: std::net::SocketAddr },
    /// Bootstrapped the home on the external cluster whose chain is
    /// `deployment`, trusting its `consensus_key`.
    ExternalHost {
        #[serde(deserialize_with = "external_vera::deserialize_rpc_urls")]
        rpc_urls: Vec<String>,
        deployment: u64,
        consensus_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finality_transition: Option<VeraClusterTransition>,
    },
    /// Joined a home on an external cluster from the `anchor` its
    /// bootstrapping device exported, with the account-signed registration
    /// of its Node.
    ExternalFollower {
        #[serde(deserialize_with = "external_vera::deserialize_rpc_urls")]
        rpc_urls: Vec<String>,
        anchor: Box<VeraDeploymentAnchor>,
        device_registration: Option<serde_json::Value>,
    },
}

impl Default for VeraConnection {
    fn default() -> Self {
        Self::Solo {
            sealed_bulletin: false,
        }
    }
}

impl SharedDevice {
    /// Whether the device runs no node and reaches an external cluster.
    pub fn is_external(&self) -> bool {
        match self {
            Self::Active | Self::Backup { .. } => false,
            Self::ExternalHost { .. } | Self::ExternalFollower { .. } => true,
        }
    }
}

impl VeraConnection {
    /// Whether the home hosts no Vera node of its own: it runs on an
    /// external cluster or verifies against the home another node hosts
    /// (`StoreMigration.Deployment.DeploymentMode.isExternal`).
    pub fn is_external(&self) -> bool {
        match self {
            Self::Solo { .. } => false,
            Self::Shared { device, .. } => device.is_external(),
            Self::Client { .. } => true,
        }
    }

    /// Whether this device creates the home's device group, signing with
    /// the account's key: the active device of a new shared home, or the
    /// device that bootstraps a home on an external cluster.
    pub fn is_creator(&self) -> bool {
        matches!(
            self,
            Self::Shared {
                device: SharedDevice::Active | SharedDevice::ExternalHost { .. },
                ..
            }
        )
    }

    /// Who defines the built-in collections of a home this connection
    /// creates.
    pub fn built_in_definer(&self) -> Definer {
        built_in_definer(matches!(self, Self::Client { .. }))
    }

    pub fn shared_account(&self) -> Option<&identity::Did> {
        match self {
            Self::Shared { account, .. } => Some(account),
            Self::Solo { .. } | Self::Client { .. } => None,
        }
    }

    pub fn rpc_urls(&self) -> Option<&[String]> {
        match self {
            Self::Shared {
                device:
                    SharedDevice::ExternalHost { rpc_urls, .. }
                    | SharedDevice::ExternalFollower { rpc_urls, .. },
                ..
            } => Some(rpc_urls),
            Self::Client { rpc_url, .. } => Some(std::slice::from_ref(rpc_url)),
            Self::Solo { .. }
            | Self::Shared {
                device: SharedDevice::Active | SharedDevice::Backup { .. },
                ..
            } => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Solo { .. }
            | Self::Shared {
                device: SharedDevice::Active | SharedDevice::Backup { .. },
                ..
            } => Ok(()),
            Self::Shared {
                device:
                    SharedDevice::ExternalHost {
                        rpc_urls,
                        deployment,
                        consensus_key,
                        finality_transition,
                    },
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
            Self::Shared {
                account,
                device:
                    SharedDevice::ExternalFollower {
                        rpc_urls, anchor, ..
                    },
            } => {
                normalize_rpc_urls(rpc_urls)?;
                anchor.validate()?;
                if anchor.account != *account {
                    return Err(DocumentAcpError::InvalidClusterTrust {
                        reason: "the anchor names another account".to_owned(),
                    });
                }
                Ok(())
            }
            Self::Client {
                rpc_url,
                deployment,
                home,
            } => home_client::validate(rpc_url, *deployment, home),
        }
    }
}

/// Where a home keeps its device key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeldKeys {
    /// In the Keychain, beside the home's Keychain store key.
    Keychain,
    /// Sealed under the home's store key in its encrypted keyring.
    Sealed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Deployment {
    pub consensus_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub keys: Option<HeldKeys>,
    #[serde(default)]
    pub connection: VeraConnection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transport: Option<crate::schema::catalog::SharedTransportHome>,
    /// This device's consensus listener on a shared home, as its node
    /// bound it last; every later start asks for its port again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub listen: Option<std::net::SocketAddr>,
    /// The interface the listener binds, as the device's host stated it;
    /// loopback when none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interface: Option<std::net::IpAddr>,
    /// The address the account's other devices dial this device at when it
    /// is not `listen`, as through a forwarder, as the device's host stated
    /// it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialable: Option<std::net::SocketAddr>,
    /// The account's devices, this one included, on a shared home.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub devices: Vec<HomeDevice>,
    /// What every device of a shared home that runs a node holds, whatever
    /// its part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub membership: Option<Membership>,
    /// Whether this device joined the home by pairing: it validates from the
    /// home's genesis record, where the device that created the home reopens
    /// what it created.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub joined: bool,
    /// A switch of this device's part that began and whose outcome is not
    /// recorded yet (`DeviceRole.Pending`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<PendingSwitch>,
    /// A handover certificate issued by this device whose delivery to the
    /// successor has not been confirmed yet; kept across restarts so the
    /// outgoing device stays fenced and redelivers the certificate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_handover: Option<PendingHandover>,
    /// Signed device admission awaiting a finalized receipt, retained across process exits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_device_add: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_pairing_grants: Vec<PendingPairingGrant>,
}

/// What a device of a shared home holds to take either part.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Membership {
    /// The home's genesis record, which a backup's node follows from.
    pub record: String,
    /// The account-signed registration of this device's Node, which every
    /// open checks against the account and the transport scope.
    pub registration: serde_json::Value,
}

impl Deployment {
    #[cfg(feature = "http-server")]
    pub(super) fn keep_transport(
        &mut self,
        did: &str,
        scope: crate::schema::catalog::SharedTransportHome,
    ) {
        if let Some(device) = self.devices.iter_mut().find(|device| device.node == did) {
            device.node_document = Some(scope.device_node.clone());
        }
        self.transport = Some(scope);
    }

    /// The address the home lists this device at for the account's other
    /// devices.
    pub fn listed_at(&self) -> Option<std::net::SocketAddr> {
        self.dialable.or(self.listen)
    }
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
    #[error(
        "this home's signing keys are in the macOS Keychain but could not be read (Keychain \
         error {code}). Unlock the login keychain or allow Gents access, then try again; the home \
         is unchanged"
    )]
    KeysLocked { code: i32 },
    #[error("this home's signing keys could not be read")]
    KeysUnreadable(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(
        "this home's signing keys are missing; nothing was created in their place. Restore the \
         home from a backup"
    )]
    KeysMissing,
    #[error("this home's signing keys are damaged. Restore the home from a backup")]
    KeysDamaged,
    #[error("this home's signing keys could not be kept, so the home was not created")]
    KeysNotKept(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("this home's signing keys could not be created")]
    KeysNotCreated(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("this device can join a shared home only by pairing with its active device")]
    PairingRequired,
    #[error("this home is not shared with other devices")]
    NotShared,
    #[error(
        "this home runs on an external Vera cluster and lists no devices; another device joins \
         it with the anchor and an admission from your account, not by pairing"
    )]
    OnExternalCluster,
    #[error("only the device this home currently runs on can add another device")]
    NotActive,
    #[error(
        "this device cannot add another device because your account's key is not on it; add the \
         device from the app or command line where you signed in to your account"
    )]
    AccountKeyElsewhere,
    #[error(
        "what this device received to join the home does not admit this device; pair it again"
    )]
    PairingNotRegistered,
    #[error("this device could not be added to the home; try again")]
    NotPaired(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("what this device received to join the home is damaged; pair it again")]
    PairingDamaged,
    #[error("unsupported sealed pairing version {version}; ask for a new invitation")]
    PairingEnvelopeVersion { version: u8 },
    #[error(transparent)]
    PairingRequest(#[from] gents_protocol::enrollment::EnrollmentError),
    #[error(
        "this device's request to join the home cannot receive what it needs; ask for a new \
         invitation"
    )]
    PairingUnsealed,
    #[error(
        "what this device received to join the home was sealed for another request; ask for a \
         new invitation"
    )]
    PairingWrongKey,
    #[error("what this device received to join the home could not be opened; pair it again")]
    PairingNotOpened,
    #[error("what this device received to join the home answers another request; pair it again")]
    PairingMismatch,
    #[error(
        "what this device received to join the home does not come from the device the home runs \
         on; pair it again"
    )]
    PairingNotFromActive,
    #[error("what this device received to join the home belongs to another account")]
    PairingOtherAccount,
    #[error("this home is too large to add a device to in one step")]
    PairingTooLarge,
    #[error(
        "the device asking to join the home did not say where it can be reached; ask it to \
         request a new invitation"
    )]
    PairingWithoutAddress,
    #[error("this home's list of devices is damaged. Restore the home from a backup")]
    DevicesDamaged,
    #[error("this home does not yet know where to reach the active device {holder}")]
    HolderAddressUnknown { holder: String },
    #[error("the peer address refresh does not match a listed device or is older than its current address")]
    DeviceAddressRefused,
    #[error(
        "another program took the port this home was opening for your other devices; open the \
         home again"
    )]
    ListenerTaken,
    #[error(
        "this home is unavailable: port {port} is in use by another program. Your other devices \
         reach this home at that port, so it cannot use another; close that program and open \
         the home again"
    )]
    PortHeld { port: u16 },
    #[error("this home already has as many devices as it can take")]
    TooManyDevices,
    #[error(
        "this home is moving to another of your devices; add the device once the move has \
         finished"
    )]
    HomeMoving,
    #[error("this home stopped before the device was added; open it again and add the device")]
    HomeStopped,
    #[error("your account's devices could not be changed; try again")]
    DevicesNotChanged(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(
        "Vera removed this device, but its transport grants could not be revoked; retry removal"
    )]
    DeviceGrantsNotRevoked(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error("the device was removed from Vera, but ownership of its interrupted pairing grants is unconfirmed; explicitly remove the device with your account before retrying pairing")]
    PairingGrantOwnershipUnknown,
    #[error(
        "this home did not confirm the change to your account's devices in time; it may still \
         apply, so look at your devices before you try again"
    )]
    DevicesChangeUnconfirmed,
    #[error("this home could not move to your other device; it stays on this one")]
    NotMoved(#[source] Box<dyn std::error::Error + Send + Sync>),
    /// Vera refused the switch before it accepted anything: the node runs
    /// in the part it had.
    #[error("this home did not move; it stays where it was")]
    MoveRefused(#[source] Box<dyn std::error::Error + Send + Sync>),
    #[error(
        "this home can move to this device only with your account's approval; move it from the \
         app or command line where you signed in to your account"
    )]
    MoveNeedsAccount,
    #[error("only a backup device can recover this home")]
    NotBackup,
    #[error("the account's recovery approval is invalid")]
    InvalidRecoveryApproval,
    #[error("the backup's recovery proposal changed; request and approve it again")]
    RecoveryProposalChanged,
    #[error("this home has no later Vera term for a device switch")]
    TermExhausted,
    /// The record keeps the connection of an earlier Gents' external
    /// cluster mode, which this version keeps as a shared home's part.
    #[error(
        "this home was set up on an external Vera cluster by an earlier version of Gents, whose \
         record of the cluster ({}) this version does not read. Nothing in it was changed. Set \
         the home up again: move it aside and run `gents init` with the same --vera-rpc-url and \
         {} flags as before",
        path.display(),
        if *follower { "--vera-anchor" } else { "--vera-cluster-trust" }
    )]
    OldExternalCluster { path: PathBuf, follower: bool },
    /// The record has an earlier version's embedded-home shape (earlier
    /// `host`/`follower` role or an intact solo record written before `keys`
    /// custody was recorded).
    #[error(
        "this home was created by an earlier version of Gents whose record ({}) this version \
         does not read. Nothing in it was changed. Move the home aside and set up a new home \
         instead",
        path.display()
    )]
    OldEmbeddedHome { path: PathBuf },
    #[error(transparent)]
    StoreFormat(#[from] gents_protocol::operations::install_repair::IncompatibleStore),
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
    #[error("invalid Vera home trust: its {what} does not verify")]
    InvalidHomeTrust {
        what: &'static str,
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    #[error("no healthy external Vera RPC endpoint available: {details}")]
    ExternalEndpointUnavailable { details: String },
}

impl DocumentAcpError {
    pub fn in_chain<'a>(error: &'a (dyn std::error::Error + 'static)) -> Option<&'a Self> {
        gents_protocol::error_chain::find_source::<Self>(error)
    }

    pub(crate) fn refusal(&self) -> Option<IncompatibleStoreKind> {
        match self {
            Self::StoreFormat(store) => Some(store.kind),
            Self::DeploymentDiffers { .. }
            | Self::OldExternalCluster { .. }
            | Self::OldEmbeddedHome { .. } => Some(IncompatibleStoreKind::OtherVersionSchema),
            Self::DeploymentMissing { .. }
            | Self::DeploymentReplaced { .. }
            | Self::KeysMissing
            | Self::KeysDamaged
            | Self::DevicesDamaged
            | Self::Record { .. } => Some(IncompatibleStoreKind::UnsupportedOrCorrupt),
            Self::ShareRequiresVera
            | Self::SealedBulletinRequiresVera
            | Self::Switch { .. }
            | Self::Unavailable
            | Self::NodeKeyCannotSign { .. }
            | Self::HeldUserKey
            | Self::DelegationRequired
            | Self::TransportMembership(_)
            | Self::TransportGrantsAwaitProvider
            | Self::PairingRequired
            | Self::NotShared
            | Self::OnExternalCluster
            | Self::NotActive
            | Self::AccountKeyElsewhere
            | Self::PairingNotRegistered
            | Self::NotPaired(_)
            | Self::PairingDamaged
            | Self::PairingEnvelopeVersion { .. }
            | Self::PairingRequest(_)
            | Self::PairingUnsealed
            | Self::PairingWrongKey
            | Self::PairingNotOpened
            | Self::PairingMismatch
            | Self::PairingNotFromActive
            | Self::PairingOtherAccount
            | Self::PairingTooLarge
            | Self::PairingWithoutAddress
            | Self::ListenerTaken
            | Self::PortHeld { .. }
            | Self::TooManyDevices
            | Self::HomeMoving
            | Self::HomeStopped
            | Self::HolderAddressUnknown { .. }
            | Self::DeviceAddressRefused
            | Self::DevicesNotChanged(_)
            | Self::DeviceGrantsNotRevoked(_)
            | Self::PairingGrantOwnershipUnknown
            | Self::DevicesChangeUnconfirmed
            | Self::NotMoved(_)
            | Self::MoveRefused(_)
            | Self::MoveNeedsAccount
            | Self::NotBackup
            | Self::InvalidRecoveryApproval
            | Self::RecoveryProposalChanged
            | Self::TermExhausted
            | Self::KeysLocked { .. }
            | Self::KeysUnreadable(_)
            | Self::KeysNotKept(_)
            | Self::KeysNotCreated(_)
            | Self::Inspect { .. }
            | Self::InvalidRpcUrl { .. }
            | Self::EmptyRpcUrls
            | Self::InvalidClusterTrust { .. }
            | Self::InvalidHomeTrust { .. }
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
#[cfg(feature = "embedded-node")]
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
#[cfg(feature = "embedded-node")]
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
#[cfg(feature = "embedded-node")]
pub async fn node_publication(node: &defra_node::Node) -> Result<Publication> {
    let gate = crate::node_extension::attached::<
        crate::config_client::transport_replica::TransportGate,
    >(node);
    let Some(group) = gate.as_deref().and_then(|gate| gate.admitted()) else {
        return Ok(publication(provider_of(node)));
    };
    let admitted = match group.check_receiver(node).await {
        Ok(admitted) => admitted,
        // The membership of a backup that owes requests cannot be read: it
        // publishes nothing until they are confirmed or it is active again.
        Err(_) if super::postponed_device_group::owes(node).await => false,
        Err(error) => return Err(DocumentAcpError::TransportMembership(error)),
    };
    Ok(publication_with_admission(provider_of(node), admitted))
}

/// The registered parent used when this device originates a transport record.
#[cfg(feature = "embedded-node")]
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

#[cfg(feature = "embedded-node")]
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
        DocumentAcp::Local | DocumentAcp::Vera => true,
    }
}

/// [`periodic`] for `node`, whose provider is fixed while it runs.
#[cfg(feature = "embedded-node")]
pub fn node_periodic(node: &defra_node::Node, publication: Periodic) -> PeriodicLoop {
    if crate::node_extension::attached::<crate::config_client::transport_replica::TransportGate>(
        node,
    )
    .is_some_and(|gate| gate.admitted().is_some())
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

/// `DocumentAcpChoice.Definer`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Definer {
    Node,
    Owner,
}

/// `DocumentAcpChoice.builtInDefiner`.
pub fn built_in_definer(client: bool) -> Definer {
    if client {
        Definer::Owner
    } else {
        Definer::Node
    }
}

/// Whether the owner of a home created on `document_acp` over `connection`
/// defines its built-in collections, and so creates it with their key.
pub fn defined_by_owner(document_acp: DocumentAcp, connection: &VeraConnection) -> bool {
    document_acp == DocumentAcp::Vera && connection.built_in_definer() == Definer::Owner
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
#[cfg(feature = "embedded-node")]
pub fn node_policy_ids(node: &defra_node::Node) -> &'static gents_protocol::schemas::HomePolicyIds {
    crate::node_extension::attached::<BoundPolicyIds>(node)
        .map_or_else(|| home_policy_ids(provider_of(node)), |bound| bound.ids())
}

/// Where `node` decides document access.
#[cfg(feature = "embedded-node")]
pub fn provider_of(node: &defra_node::Node) -> DocumentAcp {
    #[cfg(feature = "vera")]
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

#[cfg(feature = "embedded-node")]
pub(crate) fn refused(error: &defra_node::Error) -> Option<DocumentAcpError> {
    #[cfg(feature = "vera")]
    {
        if embedded_vera::listener_taken(error) {
            return Some(DocumentAcpError::ListenerTaken);
        }
        embedded_vera::deployment_differs(error)
            .map(|what| DocumentAcpError::DeploymentDiffers { what })
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = error;
        None
    }
}

pub fn vera_dir(data: &Path) -> PathBuf {
    data.join(VERA_DIR_NAME)
}

#[cfg(feature = "embedded-node")]
pub fn node_dir(data: &Path) -> PathBuf {
    vera_dir(data).join(NODE_DIR_NAME)
}

pub fn recorded_deployment(data: &Path) -> Result<Option<Deployment>> {
    let path = data.join(DEPLOYMENT_RECORD);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(source) => return Err(DocumentAcpError::Inspect { path, source }),
    };
    match serde_json::from_slice::<Deployment>(&bytes) {
        Ok(deployment) => {
            if !deployment.connection.is_external() && deployment.keys.is_none() {
                return Err(match deployment.connection {
                    VeraConnection::Solo { .. } => DocumentAcpError::OldEmbeddedHome { path },
                    VeraConnection::Shared { .. } | VeraConnection::Client { .. } => {
                        DocumentAcpError::KeysMissing
                    }
                });
            }
            if matches!(
                deployment.connection,
                VeraConnection::Shared {
                    device: SharedDevice::Active,
                    ..
                }
            ) && deployment.transport.is_some()
                && deployment.membership.is_none()
            {
                return Err(DocumentAcpError::OldEmbeddedHome { path });
            }
            Ok(Some(deployment))
        }
        Err(source) => Err(match older_record_error(&bytes, path.clone()) {
            Some(error) => error,
            None => DocumentAcpError::Record { path, source },
        }),
    }
}

#[cfg(feature = "vera")]
fn ensure_compatible_key_format(data: &Path) -> Result<()> {
    use gents_protocol::operations::install_repair::IncompatibleStore;
    let refusal = super::store_migration::inspect_store_refusal(data, true).map_err(|source| {
        DocumentAcpError::Inspect {
            path: data.to_path_buf(),
            source: std::io::Error::other(source),
        }
    })?;
    match refusal {
        None => Ok(()),
        Some(kind) => Err(IncompatibleStore {
            kind,
            data_path: data.to_path_buf(),
        }
        .into()),
    }
}

/// Whether the home at `data` holds the signing keys it keeps under its store
/// key `key`. Reads only: nothing is created, written or registered. A home
/// with no recorded deployment holds none, and keys sealed in the home's own
/// keyring are not a Keychain read, so only keys kept in the Keychain are read
/// back through it.
pub fn probe_held_keys(data: &Path, key: &StoreKey) -> Result<()> {
    #[cfg(feature = "vera")]
    {
        ensure_compatible_key_format(data)?;
        match recorded_deployment(data)?.and_then(|deployment| deployment.keys) {
            Some(HeldKeys::Keychain) => embedded_vera::held(data, key).map(|_| ()),
            _ => Ok(()),
        }
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = (data, key);
        Ok(())
    }
}

/// Whether `bytes` is a record written by an earlier version of Gents:
/// external cluster roles (`externalhost`, `externalfollower`) or earlier
/// embedded roles (`host`, `follower`).
fn older_record_error(bytes: &[u8], path: PathBuf) -> Option<DocumentAcpError> {
    let record: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    match record.get("connection")?.get("role")?.as_str()? {
        "externalhost" => Some(DocumentAcpError::OldExternalCluster {
            path,
            follower: false,
        }),
        "externalfollower" => Some(DocumentAcpError::OldExternalCluster {
            path,
            follower: true,
        }),
        "host" | "follower" => Some(DocumentAcpError::OldEmbeddedHome { path }),
        "shared" => {
            let device = record.get("connection")?.get("device")?;
            let is_legacy_backup = device.get("part")?.as_str() == Some("backup")
                && (device.get("record").is_some() || device.get("registration").is_some());
            is_legacy_backup.then_some(DocumentAcpError::OldEmbeddedHome { path })
        }
        _ => None,
    }
}

pub(super) fn recorded_connection(data: &Path) -> Result<Option<VeraConnection>> {
    Ok(recorded_deployment(data)?.map(|deployment| deployment.connection))
}

/// The account and device group of a shared home, as its record keeps them.
pub fn recorded_device_group(data: &Path) -> Result<Option<(identity::Did, String)>> {
    Ok(
        recorded_deployment(data)?.and_then(|deployment| match deployment.connection {
            VeraConnection::Shared { ref device, .. } if !device.is_external() => deployment
                .transport
                .map(|scope| (scope.account, scope.group)),
            VeraConnection::Solo { .. }
            | VeraConnection::Shared { .. }
            | VeraConnection::Client { .. } => None,
        }),
    )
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
        Some(VeraConnection::Solo { .. } | VeraConnection::Client { .. }) => {
            HomePolicyIds::embedded_vera()
        }
        Some(VeraConnection::Shared { .. }) => HomePolicyIds::embedded_vera_transport_v2(),
    }
}

/// The provider the store at `data` was created with.
#[cfg(feature = "embedded-node")]
pub(crate) fn recorded(data: &Path) -> Result<DocumentAcp> {
    Ok(match recorded_deployment(data)? {
        Some(_) => DocumentAcp::Vera,
        None => DocumentAcp::Local,
    })
}

/// The device key a new Vera home gives this device, kept with what else the
/// device holds once its node runs. None for a home without Vera.
#[cfg(feature = "embedded-node")]
pub(crate) struct NewDevice {
    #[cfg(feature = "vera")]
    key: Option<vera_embedded::DeviceKey>,
}

/// Once the node runs, the device key this device was given and the signing
/// material it was dealt are kept where the home keeps its store key, before
/// anything records the home as created. A shared home keeps the address its
/// node's consensus listener bound and lists this device at it.
#[cfg(feature = "http-server")]
pub(crate) async fn created(
    node: &defra_node::Node,
    requested: DocumentAcp,
    connection: &VeraConnection,
    data: &Path,
    key: &StoreKey,
    device: NewDevice,
) -> Result<Option<Deployment>> {
    match requested {
        DocumentAcp::Local => Ok(None),
        DocumentAcp::Vera => {
            let mut deployment = started(node, connection).ok_or(DocumentAcpError::Unavailable)?;
            if connection.is_external() {
                return Ok(Some(deployment));
            }
            #[cfg(feature = "vera")]
            {
                let validates = !matches!(
                    connection,
                    VeraConnection::Shared {
                        device: SharedDevice::Backup { .. },
                        ..
                    }
                );
                let key_of_device = device.key.ok_or(DocumentAcpError::Unavailable)?;
                if let VeraConnection::Shared { .. } = connection {
                    let listen = embedded_vera::bound_listen(node)?;
                    deployment.listen = Some(listen);
                    deployment.devices = vec![HomeDevice {
                        key: embedded_vera::transport_key(&key_of_device),
                        address: listen,
                        node: node
                            .node_identity_did()
                            .ok_or(DocumentAcpError::Unavailable)?
                            .to_owned(),
                        part: if validates {
                            DevicePart::Active
                        } else {
                            DevicePart::Backup
                        },
                        hub: None,
                        peer_address: None,
                        peer_address_written: None,
                        node_document: None,
                        replaced: Vec::new(),
                    }];
                }
                deployment.keys =
                    Some(embedded_vera::keep_device(key_of_device, key, &vera_dir(data)).await?);
            }
            #[cfg(not(feature = "vera"))]
            let _ = (data, key, device, &mut deployment);
            Ok(Some(deployment))
        }
    }
}

const DEPLOYMENT_RECORD_LOCK: &str = ".gents-embedded-vera-deployment.lock";

/// Acquire the home's advisory record lock serializing every read-modify-write
/// of `.gents-embedded-vera-deployment` across threads and processes so
/// concurrent membership, reachability, hub and role mutations cannot lose
/// updates.
fn lock_deployment_record(data: &Path) -> std::io::Result<crate::local::file_lock::FileLock> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(data.join(DEPLOYMENT_RECORD_LOCK))?;
    crate::local::file_lock::FileLock::exclusive(file)
}

/// What the active device whose running node is `node` holds to take either
/// part in its shared home, with the account-signed `registration` of its
/// Node.
#[cfg(feature = "vera")]
pub(crate) fn membership_of(
    node: &defra_node::Node,
    registration: serde_json::Value,
) -> Result<Membership> {
    let record = node
        .embedded_vera()
        .ok_or(DocumentAcpError::Unavailable)?
        .record()
        .to_vec();
    Ok(Membership {
        record: String::from_utf8(record).map_err(|_| DocumentAcpError::KeysDamaged)?,
        registration,
    })
}

/// The caller writes the store's lineage marker only after this returns.
pub fn record(data: &Path, deployment: &Deployment) -> std::io::Result<()> {
    use std::io::Write as _;
    let _guard = lock_deployment_record(data)?;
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

/// Replace the record [`record`] wrote, whole or not at all, using a private
/// temporary staging file in `data`.
fn rewrite_locked(data: &Path, deployment: &Deployment) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut staged = tempfile::Builder::new()
        .prefix(&format!("{DEPLOYMENT_RECORD}."))
        .suffix(".tmp")
        .tempfile_in(data)?;
    staged.write_all(&serde_json::to_vec(deployment)?)?;
    staged.as_file().sync_all()?;
    staged
        .persist(data.join(DEPLOYMENT_RECORD))
        .map_err(|error| error.error)?;
    #[cfg(unix)]
    std::fs::File::open(data)?.sync_all()?;
    Ok(())
}

/// Serialize a read-modify-write of an existing deployment record under the
/// home's single record lock. Returns `Ok(None)` without creating a lock file
/// or rewriting when no record exists or when `update` reports no change, and
/// preflights compatibility before locking so an incompatible older home is
/// never touched.
pub fn update_deployment_if_present<T>(
    data: &Path,
    update: impl FnOnce(&mut Deployment) -> Result<Option<T>>,
) -> Result<Option<T>> {
    if recorded_deployment(data)?.is_none() {
        return Ok(None);
    }
    let path = data.join(DEPLOYMENT_RECORD);
    let _guard = lock_deployment_record(data).map_err(|source| DocumentAcpError::Inspect {
        path: data.join(DEPLOYMENT_RECORD_LOCK),
        source,
    })?;
    let Some(mut deployment) = recorded_deployment(data)? else {
        return Ok(None);
    };
    let Some(output) = update(&mut deployment)? else {
        return Ok(None);
    };
    rewrite_locked(data, &deployment)
        .map_err(|source| DocumentAcpError::Inspect { path, source })?;
    Ok(Some(output))
}

/// Serialize a read-modify-write of a required deployment record under the
/// home's single record lock, preflighting compatibility before creating any
/// lock file so an incompatible older home is never touched.
pub fn update_deployment<T>(
    data: &Path,
    update: impl FnOnce(&mut Deployment) -> Result<Option<T>>,
) -> Result<Option<T>> {
    let path = data.join(DEPLOYMENT_RECORD);
    if recorded_deployment(data)?.is_none() {
        return Err(DocumentAcpError::DeploymentMissing { path });
    }
    let _guard = lock_deployment_record(data).map_err(|source| DocumentAcpError::Inspect {
        path: data.join(DEPLOYMENT_RECORD_LOCK),
        source,
    })?;
    let mut deployment = recorded_deployment(data)?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing { path: path.clone() })?;
    let Some(output) = update(&mut deployment)? else {
        return Ok(None);
    };
    rewrite_locked(data, &deployment)
        .map_err(|source| DocumentAcpError::Inspect { path, source })?;
    Ok(Some(output))
}

/// Whether a started node serves the home its record describes (Lean
/// `DocumentAcpChoice.acceptsDeployment`): a device on an external cluster
/// hosts no node and reaches the recorded deployment; every other device
/// hosts its node.
#[cfg(any(test, feature = "vera"))]
fn accepts_deployment(external: bool, hosted: bool, same_deployment: bool) -> bool {
    external != hosted && same_deployment
}

#[cfg(feature = "embedded-node")]
fn started(node: &defra_node::Node, connection: &VeraConnection) -> Option<Deployment> {
    #[cfg(feature = "vera")]
    {
        let hosted = node.embedded_vera_trust();
        let (key, same_deployment) = match connection {
            VeraConnection::Shared {
                device: SharedDevice::ExternalFollower { anchor, .. },
                ..
            } => {
                use acp::RemotePolicies as _;
                let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
                (
                    Some(anchor.consensus_key.clone()),
                    audience.genesis_id == Some(anchor.genesis_id)
                        && audience.deployment == anchor.deployment,
                )
            }
            VeraConnection::Shared {
                device:
                    SharedDevice::ExternalHost {
                        deployment,
                        consensus_key,
                        ..
                    },
                ..
            } => {
                use acp::RemotePolicies as _;
                let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
                (
                    Some(consensus_key.clone()),
                    audience.genesis_id.is_some() && audience.deployment == *deployment,
                )
            }
            VeraConnection::Client {
                deployment, home, ..
            } => {
                use acp::RemotePolicies as _;
                let audience = node.vera_acp()?.light_client_status().ok()?.delegation?;
                (
                    Some(home.historical_key.clone()),
                    audience.genesis_id == Some(home.genesis) && audience.deployment == *deployment,
                )
            }
            VeraConnection::Solo { .. }
            | VeraConnection::Shared {
                device: SharedDevice::Active | SharedDevice::Backup { .. },
                ..
            } => (
                hosted
                    .as_ref()
                    .map(|trust| hex::encode(&trust.home.historical_key)),
                true,
            ),
        };
        if !accepts_deployment(connection.is_external(), hosted.is_some(), same_deployment) {
            return None;
        }
        Some(Deployment {
            consensus_key: key?,
            keys: None,
            connection: connection.clone(),
            transport: None,
            listen: None,
            interface: None,
            dialable: None,
            devices: Vec::new(),
            membership: None,
            joined: false,
            pending: None,
            pending_handover: None,
            pending_device_add: None,
            pending_pairing_grants: Vec::new(),
        })
    }
    #[cfg(not(feature = "vera"))]
    {
        let _ = (node, connection);
        None
    }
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

#[cfg(feature = "embedded-node")]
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
#[cfg(feature = "embedded-node")]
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

#[cfg(feature = "embedded-node")]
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

#[cfg(feature = "embedded-node")]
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

/// [`admit`] for the home a serving creates over `connection`: a home on
/// the node's own store takes no Vera connection.
#[cfg(feature = "http-server")]
fn admit_created(
    data: &Path,
    requested: DocumentAcp,
    connection: &VeraConnection,
    shared_sealed_bulletin: bool,
    node: &dyn NodeIdentity,
) -> Result<DocumentAcp> {
    match admit(data, true, requested, node, cfg!(feature = "vera"))? {
        DocumentAcp::Local
            if shared_sealed_bulletin
                || matches!(
                    connection,
                    VeraConnection::Solo {
                        sealed_bulletin: true
                    }
                ) =>
        {
            Err(DocumentAcpError::SealedBulletinRequiresVera)
        }
        DocumentAcp::Local if !matches!(connection, VeraConnection::Solo { .. }) => {
            Err(DocumentAcpError::ShareRequiresVera)
        }
        admitted => Ok(admitted),
    }
}

/// What the home a serving creates must satisfy before anything of it is
/// written, so a refused home leaves nothing a corrected serving trips on:
/// its choice is admitted (`DocumentAcpChoice.admit` on a fresh store), its
/// connection is well formed, and a client of another node's home verifies
/// that home's trust and reaches the deployment it names.
#[cfg(feature = "http-server")]
pub(crate) async fn ensure_creatable(
    data: &Path,
    requested: DocumentAcp,
    connection: &VeraConnection,
    node: &dyn NodeIdentity,
) -> Result<()> {
    if admit_created(data, requested, connection, false, node)? == DocumentAcp::Local {
        return Ok(());
    }
    connection.validate()?;
    #[cfg(feature = "vera")]
    if let VeraConnection::Client {
        rpc_url,
        deployment,
        home,
    } = connection
    {
        home.verified()?;
        home_client::ensure_served(rpc_url, *deployment).await?;
    }
    Ok(())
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

#[cfg(feature = "embedded-node")]
pub async fn configure(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder> {
    configure_with_hooks(builder, data, key, requested, node, None, ListenAsk::Kept).await
}

#[cfg(feature = "embedded-node")]
pub async fn configure_with_hooks(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    hooks: Option<&dyn SharedHomeLifecycle>,
    listen: ListenAsk,
) -> Result<defra_node::NodeBuilder> {
    apply(
        builder,
        data,
        key,
        Open::Serve(listen),
        requested,
        node,
        hooks,
    )
    .await
    .map(|(builder, _)| builder)
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn configure_preflight(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    hooks: Option<&dyn SharedHomeLifecycle>,
    listen: ListenAsk,
) -> Result<defra_node::NodeBuilder> {
    apply(
        builder,
        data,
        key,
        Open::Preflight(listen),
        requested,
        node,
        hooks,
    )
    .await
    .map(|(builder, _)| builder)
}

#[cfg(feature = "embedded-node")]
enum Open<'a> {
    #[cfg(feature = "http-server")]
    Fresh(&'a VeraConnection, bool),
    /// A paired device's new home, from the record the pairing gives it and
    /// the device key it carries, which the home keeps once its node runs.
    #[cfg(feature = "vera")]
    Paired(&'a Deployment, Box<vera_embedded::DeviceKey>, ListenAsk),
    #[cfg_attr(not(feature = "vera"), expect(dead_code))]
    Preflight(ListenAsk),
    #[cfg_attr(not(feature = "vera"), expect(dead_code))]
    Serve(ListenAsk),
    #[cfg(not(feature = "http-server"))]
    _Marker(std::convert::Infallible, std::marker::PhantomData<&'a ()>),
}

#[cfg(all(test, feature = "vera"))]
pub(crate) async fn configure_fresh(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    connection: &VeraConnection,
) -> Result<(defra_node::NodeBuilder, NewDevice)> {
    configure_fresh_with_bulletin(builder, data, key, requested, node, connection, false).await
}

#[cfg(feature = "http-server")]
pub(crate) async fn configure_fresh_with_bulletin(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    connection: &VeraConnection,
    shared_sealed_bulletin: bool,
) -> Result<(defra_node::NodeBuilder, NewDevice)> {
    if shared_sealed_bulletin
        && !matches!(
            connection,
            VeraConnection::Shared {
                device: SharedDevice::Active,
                ..
            }
        )
    {
        return Err(DocumentAcpError::SealedBulletinRequiresVera);
    }
    let open = Open::Fresh(connection, shared_sealed_bulletin);
    apply(builder, data, key, open, requested, node, None).await
}

/// The builder of the new home of the device `paired` describes at `data`,
/// whose node asks for the port `listen` names.
#[cfg(feature = "vera")]
pub(crate) async fn configure_paired(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    paired: &super::backend_protection::PairedDeployment,
    hooks: &dyn SharedHomeLifecycle,
    listen: ListenAsk,
) -> Result<defra_node::NodeBuilder> {
    apply(
        builder,
        data,
        key,
        Open::Paired(&paired.deployment, Box::new(paired.device.clone()), listen),
        DocumentAcp::Vera,
        node,
        Some(hooks),
    )
    .await
    .map(|(builder, _)| builder)
}

/// Build the embedded Vera configuration for serving the existing home at
/// `data`, using `hooks` for shared-home role/listener resolution.
#[cfg(feature = "vera")]
pub fn vera_config_for_serve(
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    hooks: &dyn SharedHomeLifecycle,
) -> Result<defra_node::EmbeddedVeraConfig> {
    ensure_compatible_key_format(data)?;
    vera_config(
        data,
        key,
        Open::Serve(ListenAsk::Kept),
        false,
        node,
        Some(hooks),
    )
    .map(|(config, _)| config)
}

#[cfg(feature = "embedded-node")]
async fn apply(
    builder: defra_node::NodeBuilder,
    data: &Path,
    key: &StoreKey,
    open: Open<'_>,
    requested: DocumentAcp,
    node: &Arc<dyn NodeIdentity>,
    hooks: Option<&dyn SharedHomeLifecycle>,
) -> Result<(defra_node::NodeBuilder, NewDevice)> {
    let available = cfg!(feature = "vera");
    let fresh = match open {
        #[cfg(feature = "http-server")]
        Open::Fresh(..) => true,
        #[cfg(feature = "vera")]
        Open::Paired(..) => true,
        Open::Preflight(_) | Open::Serve(_) => false,
        #[cfg(not(feature = "http-server"))]
        Open::_Marker(never, _) => match never {},
    };
    let admitted = match &open {
        #[cfg(feature = "http-server")]
        Open::Fresh(connection, shared_sealed_bulletin) => admit_created(
            data,
            requested,
            connection,
            *shared_sealed_bulletin,
            node.as_ref(),
        )?,
        _ => admit(data, fresh, requested, node.as_ref(), available)?,
    };
    match admitted {
        DocumentAcp::Local => Ok((
            builder,
            NewDevice {
                #[cfg(feature = "vera")]
                key: None,
            },
        )),
        #[cfg(feature = "vera")]
        DocumentAcp::Vera => {
            if let Some(connection) = external_connection(data, &open)? {
                let builder = configure_cluster(builder, &connection, data, key, node).await?;
                return Ok((builder, NewDevice { key: None }));
            }
            let (config, device) = vera_config(data, key, open, fresh, node, hooks)?;
            Ok((builder.with_embedded_vera(config), device))
        }
        #[cfg(not(feature = "vera"))]
        DocumentAcp::Vera => {
            let _ = (key, hooks);
            Err(DocumentAcpError::Unavailable)
        }
    }
}

/// The connection of a home that hosts no Vera node of its own; none for
/// any other home.
#[cfg(feature = "vera")]
fn external_connection(data: &Path, open: &Open<'_>) -> Result<Option<VeraConnection>> {
    let connection = match open {
        Open::Fresh(connection, _) => (*connection).clone(),
        Open::Paired(..) => return Ok(None),
        Open::Preflight(_) | Open::Serve(_) => {
            recorded_deployment(data)?
                .ok_or_else(|| DocumentAcpError::DeploymentMissing {
                    path: data.join(DEPLOYMENT_RECORD),
                })?
                .connection
        }
    };
    Ok(connection.is_external().then_some(connection))
}

/// The builder of a home that hosts no Vera node: its node reaches the
/// healthiest of the external cluster's validators it is configured with,
/// or the one address the home it verifies against serves.
#[cfg(feature = "vera")]
async fn configure_cluster(
    builder: defra_node::NodeBuilder,
    connection: &VeraConnection,
    data: &Path,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
) -> Result<defra_node::NodeBuilder> {
    connection.validate()?;
    if let VeraConnection::Client {
        rpc_url,
        deployment,
        home,
    } = connection
    {
        home_client::ensure_served(rpc_url, *deployment).await?;
        return embedded_vera::configure_home_client(
            builder,
            rpc_url,
            *deployment,
            home.verified()?,
            data,
            key,
            node,
        );
    }
    let (rpc_urls, target) = match connection {
        VeraConnection::Shared {
            device:
                SharedDevice::ExternalFollower {
                    rpc_urls, anchor, ..
                },
            ..
        } => (
            rpc_urls,
            (
                &anchor.consensus_key,
                anchor.deployment,
                Some(anchor.genesis_id),
                anchor.finality_transition.as_ref(),
            ),
        ),
        VeraConnection::Shared {
            device:
                SharedDevice::ExternalHost {
                    rpc_urls,
                    deployment,
                    consensus_key,
                    finality_transition,
                },
            ..
        } => (
            rpc_urls,
            (
                consensus_key,
                *deployment,
                finality_transition.as_ref().map(|pins| pins.genesis_id),
                finality_transition.as_ref().map(|pins| &pins.checkpoint),
            ),
        ),
        VeraConnection::Solo { .. }
        | VeraConnection::Client { .. }
        | VeraConnection::Shared {
            device: SharedDevice::Active | SharedDevice::Backup { .. },
            ..
        } => return Err(DocumentAcpError::Unavailable),
    };
    let (consensus_key, deployment_id, genesis_id, finality_transition) = target;
    let selected = select_healthy_rpc_url(rpc_urls, deployment_id).await?;
    embedded_vera::configure_external(
        builder,
        embedded_vera::ExternalVeraTarget {
            rpc_url: &selected.url,
            consensus_key,
            deployment_id,
            genesis_id,
            finality_transition,
        },
        data,
        key,
        node,
    )
}

#[cfg(feature = "vera")]
fn active_needs_record(joined: bool, pending_activation: bool) -> bool {
    joined || pending_activation
}

#[cfg(all(test, feature = "vera"))]
#[test]
fn active_record_requirement_matches_the_model() {
    gents_lean_vocab::families::device_role_active_needs_record::replay(|input| {
        active_needs_record(input.joined, input.pending_activation)
    });
}

/// The configuration of the embedded node of the Vera home at `data`, and
/// the device key a new home gives this device.
#[cfg(feature = "vera")]
fn vera_config(
    data: &Path,
    key: &StoreKey,
    open: Open<'_>,
    fresh: bool,
    node: &Arc<dyn NodeIdentity>,
    hooks: Option<&dyn SharedHomeLifecycle>,
) -> Result<(defra_node::EmbeddedVeraConfig, NewDevice)> {
    let recorded;
    let starting;
    let mut given = None;
    let shared_sealed_bulletin = matches!(open, Open::Fresh(_, true));
    let ask = match open {
        Open::Paired(_, _, ask) | Open::Preflight(ask) | Open::Serve(ask) => ask,
        _ => ListenAsk::Kept,
    };
    let (connection, held, kept, devices) = match open {
        Open::Fresh(connection, _) => (connection, None, None, Vec::new()),
        Open::Paired(deployment, device, _) => {
            given = Some(device);
            (
                &deployment.connection,
                None,
                Some(deployment),
                deployment.devices.clone(),
            )
        }
        Open::Preflight(_) | Open::Serve(_) => {
            recorded =
                recorded_deployment(data)?.ok_or_else(|| DocumentAcpError::DeploymentMissing {
                    path: data.join(DEPLOYMENT_RECORD),
                })?;
            let is_shared_embedded = matches!(
                recorded.connection,
                VeraConnection::Shared {
                    device: SharedDevice::Active | SharedDevice::Backup { .. },
                    ..
                }
            );
            starting = if is_shared_embedded {
                let hooks = hooks.ok_or(DocumentAcpError::Unavailable)?;
                hooks.starting_connection(&recorded)
            } else {
                recorded.connection.clone()
            };
            (
                &starting,
                Some(recorded.keys),
                Some(&recorded),
                recorded.devices.clone(),
            )
        }
    };
    let (listen, dialable) = match kept {
        Some(kept) if kept.listen.is_some() => {
            let listener = match hooks {
                Some(hooks) => hooks.listen_address(kept, node.did(), ask),
                None => kept.listen,
            };
            (listener, kept.dialable)
        }
        _ => (None, None),
    };
    if connection.is_external() {
        return Err(DocumentAcpError::Unavailable);
    }
    let mut new_device = None;
    let genesis = || -> Result<Vec<u8>> {
        kept.and_then(|kept| kept.membership.as_ref())
            .map(|membership| membership.record.clone().into_bytes())
            .ok_or(DocumentAcpError::PairingRequired)
    };
    let role = match (connection, held) {
        (
            VeraConnection::Shared {
                device: SharedDevice::Backup { active },
                ..
            },
            held,
        ) => embedded_vera::Role::Backup {
            record: genesis()?,
            active: *active,
            keys: match held {
                None => {
                    embedded_vera::Keys::New(given.take().ok_or(DocumentAcpError::PairingRequired)?)
                }
                Some(Some(held)) => embedded_vera::Keys::Held(held),
                Some(None) => return Err(DocumentAcpError::KeysMissing),
            },
        },
        (_, None) => {
            let device = embedded_vera::new_device()?;
            new_device = Some(device.clone());
            embedded_vera::Role::Active {
                keys: embedded_vera::Keys::New(Box::new(device)),
                record: None,
            }
        }
        (_, Some(Some(held))) => embedded_vera::Role::Active {
            keys: embedded_vera::Keys::Held(held),
            record: match kept {
                Some(kept)
                    if active_needs_record(
                        kept.joined,
                        matches!(kept.pending, Some(PendingSwitch::Active)),
                    ) =>
                {
                    Some(genesis()?)
                }
                _ => None,
            },
        },
        (_, Some(None)) => return Err(DocumentAcpError::KeysMissing),
    };
    if given.is_some() {
        return Err(DocumentAcpError::PairingDamaged);
    }
    if !fresh {
        ensure_present(data)?;
    }
    let account = connection.shared_account();
    let sealed_bulletin = match connection {
        VeraConnection::Solo { sealed_bulletin } => *sealed_bulletin,
        VeraConnection::Client { .. } => return Err(DocumentAcpError::Unavailable),
        VeraConnection::Shared { .. } => match kept.and_then(|kept| kept.membership.as_ref()) {
            Some(membership) => embedded_vera::sealed_bulletin(membership.record.as_bytes())?,
            None => shared_sealed_bulletin,
        },
    };
    let config = embedded_vera::config(
        &embedded_vera::Place {
            node_dir: &node_dir(data),
            root: &vera_dir(data),
            listen,
            dialable,
            rpc_listen: None,
        },
        account,
        sealed_bulletin,
        key,
        node,
        role,
        &devices,
    )?;
    Ok((config, NewDevice { key: new_device }))
}
