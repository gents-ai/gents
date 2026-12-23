//! What this device of a shared home does for the account's other devices
//! that reach it over the channel between them (`DeviceChannel` in the Lean
//! model): it signs its letters with its transport key, tells which keys
//! the home's state lists, and answers where it stands, approves a term
//! change and takes the home over. The channel itself, the letters and their
//! transport, belong to the peer layer above.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use gents_store::local::backend_protection::PreflightProtectedBackendStore;
use gents_store::local::document_acp::device_transport::{
    DeviceTransportKeys, StagedDeviceTransport,
};
use gents_store::local::document_acp::{
    embedded_vera, node_dir, recorded_deployment, DocumentAcp, DocumentAcpError, HomeDevice,
    HostAnswer, RelayedAddress, SharedDevice, VeraConnection, DEPLOYMENT_RECORD,
};
use gents_store::local::store_key::StoreKey;
use nuclei::sync::{watch, Mutex};
use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use vera_embedded::{DeviceApproval, DeviceKey, TermCertificate, TermChange};

use super::device_state::{key_bytes, membership_changes, record_of, StateRecord};
use super::devices::DeviceList;
use super::{recorded_devices, switch, Moved, Result};

mod account_recovery;

/// File name under the store's data directory where accepted device-channel
/// nonces are persisted across restarts.
pub const NONCES_FILE_NAME: &str = ".gents-device-channel-nonces.json";

/// Every letter between the account's devices is signed under this domain,
/// so a transport key's signature of a letter is never one of anything else
/// the key signs, such as a term change.
const LETTER_DOMAIN: &[u8] = b"gents device channel letter v1\0";

/// Where a device of the home stands, as it tells another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    /// Whether its node validates the home.
    pub active: bool,
    /// The height of the newest block its node verified.
    pub height: u64,
    /// Whether this backup's running node is eligible at its cut and holds its required transport credentials.
    pub takeover_ready: bool,
    /// The installed term of a responding holder. Vera checks it before following.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<Box<TermCertificate>>,
}

/// Why a device did not approve a term change.
#[derive(Debug, thiserror::Error)]
pub enum ApprovalError {
    /// It approved this other change for the term, or one of a later term:
    /// it approves one change per term.
    #[error("the device approved another change of the active device")]
    ApprovedOther(Box<TermChange>),
    /// It does not stand behind the change now.
    #[error("the device did not approve the change of the active device: {0}")]
    Refused(String),
    /// The remote device answered with an authenticated signed refusal (for
    /// example, clock-skew `Stale`), proving it is reachable and alive.
    #[error("the device answered with a signed refusal: {0}")]
    AnsweredRefused(String),
    /// It could not be asked, or did not answer.
    #[error("the device was not reached to approve the change of the active device")]
    Unreached(#[source] Box<dyn std::error::Error + Send + Sync>),
}

impl ApprovalError {
    /// The approval error a hosted node's refusal is.
    ///
    /// External premise: `HostedNode::approve_term` fails with
    /// `TermRefusal::Approved` carrying the change the device approved
    /// instead, with another `HostError::Approve` for any other refusal, and
    /// with any other error when the node does not run.
    pub fn of_node(error: vera_embedded::Error) -> Self {
        match error.term_refusal() {
            Some(vera_embedded::TermRefusal::Approved(approved)) => {
                Self::ApprovedOther(approved.clone())
            }
            Some(refusal) => Self::Refused(refusal.to_string()),
            None => Self::Unreached(Box::new(error)),
        }
    }
}

/// Why a device did not take the home over when another asked it to.
#[derive(Debug, thiserror::Error)]
pub enum TakeOverError {
    /// It refused the certificate before accepting anything.
    #[error("the device refused to take the home over: {0}")]
    Refused(String),
    /// It could not be asked, did not answer, or failed after it may have
    /// accepted the certificate.
    #[error("the device did not confirm that it took the home over")]
    Unconfirmed(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// This device of a shared home, as the channel between the account's
/// devices reaches it.
pub struct HomeDesk {
    data: PathBuf,
    key: StoreKey,
    device: DeviceKey,
    home: String,
    node: OnceLock<Weak<defra_node::Node>>,
    // When a call needs both locks, membership changes precede switching.
    switching: Arc<Mutex<()>>,
    active: watch::Sender<bool>,
}

impl HomeDesk {
    /// The desk of the shared home at `data`, whose store key is `key`; none
    /// for a home that is not shared or runs no node. It answers once
    /// [`attach`](Self::attach) gives it the home's running node.
    pub fn open(data: &Path, key: &StoreKey) -> Result<Option<Self>> {
        let Some(deployment) = recorded_deployment(data)? else {
            return Ok(None);
        };
        if deployment.membership.is_none() || deployment.connection.is_external() {
            return Ok(None);
        }
        let initially_active = matches!(
            deployment.connection,
            VeraConnection::Shared {
                device: SharedDevice::Active,
                ..
            }
        );
        let device = embedded_vera::held(data, key)?;
        let (active, _) = watch::channel(initially_active);
        Ok(Some(Self {
            data: data.to_path_buf(),
            key: key.duplicate(),
            device,
            home: deployment.consensus_key,
            node: OnceLock::new(),
            switching: Arc::default(),
            active,
        }))
    }

    /// Async counterpart to [`open`](Self::open) that runs record and keychain
    /// reads on the blocking pool so callers never block a runtime thread.
    pub async fn open_async(data: PathBuf, key: StoreKey) -> Result<Option<Self>> {
        let path = data.join(DEPLOYMENT_RECORD);
        nuclei::task::spawn_blocking(move || Self::open(&data, &key))
            .join()
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source.to_string()),
            })?
    }

    /// Open a preflighted home's desk asynchronously when its document ACP is
    /// Vera; returns `Ok(None)` for local homes or homes without a shared desk.
    pub async fn open_preflight_async(
        preflight: &PreflightProtectedBackendStore<'_>,
        key: &StoreKey,
    ) -> Result<Option<Self>> {
        if preflight.document_acp() != DocumentAcp::Vera {
            return Ok(None);
        }
        Self::open_async(preflight.data_path().to_path_buf(), key.duplicate()).await
    }

    pub(super) fn data_path(&self) -> &Path {
        &self.data
    }

    /// Subscribe to live transitions of whether this device is the shared
    /// home's active validator.
    pub fn subscribe_active(&self) -> watch::Receiver<bool> {
        self.active.subscribe()
    }

    pub(crate) fn set_active(&self, active: bool) {
        self.active.send_if_modified(|current| {
            if *current == active {
                false
            } else {
                *current = active;
                true
            }
        });
    }

    /// Answer for the home's running `node` from now on.
    pub fn attach(&self, node: &Arc<defra_node::Node>) {
        let _ = self.node.set(Arc::downgrade(node));
    }

    fn node(&self) -> Result<Arc<defra_node::Node>> {
        self.node
            .get()
            .and_then(Weak::upgrade)
            .filter(|node| !node.is_shutdown())
            .ok_or(DocumentAcpError::HomeStopped)
    }

    /// The home the letters of its devices name: its deployment's consensus
    /// key.
    pub fn home(&self) -> &str {
        &self.home
    }

    /// The account entitled to approve changes to this shared home.
    pub fn shared_account(&self) -> Result<identity::Did> {
        recorded_deployment(&self.data)?
            .and_then(|deployment| deployment.connection.shared_account().cloned())
            .ok_or(DocumentAcpError::NotShared)
    }

    /// This device's transport key, as the home's state lists it.
    pub fn own_key(&self) -> String {
        embedded_vera::transport_key(&self.device)
    }

    /// Stage this device's hybrid validator transport key for an enrollment challenge.
    pub async fn stage_validator_transport(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        retained: Option<[u8; 32]>,
    ) -> Result<StagedDeviceTransport> {
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        if context.genesis_id != hosted.genesis_id()
            || context.device.as_slice() != self.device.public_key().as_ref()
        {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        let roster = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        if !roster
            .get(&context.device)
            .is_some_and(|entry| entry.removed.is_none() && entry.admission == context.admission)
        {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        let keys = DeviceTransportKeys::for_home(&self.data, &self.key);
        nuclei::task::spawn_blocking(move || keys.stage(&context, retained))
            .join()
            .await
            .map_err(|error| DocumentAcpError::DevicesNotChanged(error.to_string().into()))?
            .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))
    }

    /// Keep a locally verified binding for the next host start.
    pub async fn install_validator_transport(
        &self,
        context: vera_embedded::DeviceTransportEnrollmentContext,
        evidence: vera_embedded::DeviceTransportEvidence,
    ) -> Result<()> {
        let _switching = self.switching.lock().await;
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        if context.genesis_id != hosted.genesis_id()
            || context.device.as_slice() != self.device.public_key().as_ref()
        {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        DeviceTransportKeys::for_home(&self.data, &self.key)
            .install(hosted, node_dir(&self.data), context, evidence)
            .await
            .map_err(|error| DocumentAcpError::DevicesNotChanged(Box::new(error)))
    }

    /// Where the device channel persists its active replay-protection nonce
    /// window so accepted nonces survive process restarts.
    pub fn nonces_path(&self) -> PathBuf {
        self.data.join(NONCES_FILE_NAME)
    }

    /// This device's own Vera consensus address (dialable or bound listen
    /// address), for sharing with newly-listed peers over the signed channel.
    pub async fn own_vera_address(&self) -> Result<Option<std::net::SocketAddr>> {
        let data = self.data.clone();
        let path = data.join(DEPLOYMENT_RECORD);
        nuclei::task::spawn_blocking(move || {
            Ok(recorded_deployment(&data)?.and_then(|deployment| deployment.listed_at()))
        })
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })?
    }

    pub async fn listed_peers_with_addresses(&self) -> Result<Vec<HomeDevice>> {
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let state = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        let own = self.own_key();
        let data = self.data.clone();
        let path = data.join(DEPLOYMENT_RECORD);
        let devices = nuclei::task::spawn_blocking(move || recorded_devices(&data))
            .join()
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source.to_string()),
            })??;
        let mut peers = Vec::new();
        for device in devices {
            if device.key == own || device.peer_address.is_none() {
                continue;
            }
            let key = key_bytes(&embedded_vera::device_key(&device.key)?)?;
            if record_of(Some(&state), &key) == StateRecord::Listed {
                peers.push(device);
            }
        }
        Ok(peers)
    }

    pub async fn active_peer_key(&self) -> Result<Option<String>> {
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        if hosted.is_active().await
            || gents_store::local::document_acp::node_provider_time(&node).is_none()
        {
            return Ok(None);
        }
        let data = self.data.clone();
        let path = data.join(DEPLOYMENT_RECORD);
        let Some(deployment) = nuclei::task::spawn_blocking(move || recorded_deployment(&data))
            .join()
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source.to_string()),
            })??
        else {
            return Ok(None);
        };
        let VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        } = deployment.connection
        else {
            return Ok(None);
        };
        if deployment.pending.is_some() {
            return Ok(None);
        }
        Ok(Some(incumbent_key(hosted).await?))
    }

    /// This device's signature of `letter`, in hexadecimal.
    pub fn sign(&self, letter: &[u8]) -> String {
        let encoded = zeroize::Zeroizing::new(self.device.encode());
        let seed = zeroize::Zeroizing::new(
            <[u8; 32]>::try_from(encoded.as_slice()).expect("a 32-byte seed"),
        );
        sign_letter(&seed, letter).1
    }

    /// Whether the home's state lists the device with transport key `key`
    /// and has not removed it.
    pub async fn listed(&self, key: &str) -> Result<bool> {
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let mut raw = [0; 32];
        hex::decode_to_slice(key, &mut raw).map_err(|_| DocumentAcpError::DevicesDamaged)?;
        let state = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        Ok(record_of(Some(&state), &raw) == StateRecord::Listed)
    }

    pub async fn refresh_peer_address(
        &self,
        key: String,
        address: String,
        vera_address: Option<std::net::SocketAddr>,
        written: u64,
        matches_enrolled_peer: impl FnOnce(&str) -> bool + Send + 'static,
    ) -> Result<()> {
        let node = self.node()?;
        let membership_lock = membership_changes(&node);
        let _membership = membership_lock.0.lock().await;
        let _switching = self.switching.lock().await;
        let listed = key != self.own_key() && self.listed(&key).await?;
        let data = self.data.clone();
        let own_did = node
            .node_identity_did()
            .ok_or(DocumentAcpError::Unavailable)?
            .to_owned();
        let had_vera = vera_address.is_some();
        let path = data.join(DEPLOYMENT_RECORD);
        let devices = nuclei::task::spawn_blocking(move || -> Result<_> {
            DeviceList::of(&data).refresh_peer_address(
                &key,
                listed,
                address,
                vera_address,
                written,
                matches_enrolled_peer,
            )?;
            if had_vera {
                let all = DeviceList::of(&data).read()?;
                Ok(Some(embedded_vera::others(&all, &own_did)?))
            } else {
                Ok(None)
            }
        })
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })??;
        if let Some(devices) = devices {
            if let Err(error) = node.set_embedded_vera_devices(devices).await {
                tracing::debug!(
                    %error,
                    "live Vera roster refresh after address update did not apply yet"
                );
            }
        }
        Ok(())
    }

    /// The addresses this device holds of the home's devices other than
    /// itself and `asker`, to answer `asker`'s address refresh with
    /// (`DeviceList.acceptsRelayedAddress`).
    pub async fn relayable_addresses(&self, asker: &str) -> Result<Vec<RelayedAddress>> {
        let node = self.node()?;
        let own_did = node
            .node_identity_did()
            .ok_or(DocumentAcpError::Unavailable)?
            .to_owned();
        let data = self.data.clone();
        let asker = asker.to_owned();
        let path = data.join(DEPLOYMENT_RECORD);
        nuclei::task::spawn_blocking(move || DeviceList::of(&data).relayable(&asker, &own_did))
            .join()
            .await
            .map_err(|source| DocumentAcpError::Inspect {
                path,
                source: std::io::Error::other(source.to_string()),
            })?
    }

    /// Keep the addresses another device of the home relayed that
    /// `DeviceList.acceptsRelayedAddress` accepts: of devices the home's
    /// state lists, at the transport peer `same_peer` finds in the address
    /// held, written later than the address held. The running node dials the
    /// devices at what was kept.
    pub async fn take_relayed_addresses(
        &self,
        relayed: Vec<RelayedAddress>,
        same_peer: impl Fn(&str, &str) -> bool + Send + 'static,
    ) -> Result<()> {
        if relayed.len() > super::devices::MAX_SHARED_HOME_DEVICES {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        let mut unique = rapidhash::RapidHashSet::default();
        if !relayed.iter().all(|entry| unique.insert(&entry.key)) {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        let node = self.node()?;
        let membership_lock = membership_changes(&node);
        let _membership = membership_lock.0.lock().await;
        let _switching = self.switching.lock().await;
        let own_key = self.own_key();
        let mut listed = rapidhash::RapidHashSet::default();
        for entry in &relayed {
            if entry.key != own_key && self.listed(&entry.key).await? {
                listed.insert(entry.key.clone());
            }
        }
        let own_did = node
            .node_identity_did()
            .ok_or(DocumentAcpError::Unavailable)?
            .to_owned();
        let data = self.data.clone();
        let path = data.join(DEPLOYMENT_RECORD);
        let devices = nuclei::task::spawn_blocking(move || -> Result<_> {
            let list = DeviceList::of(&data);
            if !list.take_relayed(&own_did, &relayed, |key| listed.contains(key), same_peer)? {
                return Ok(None);
            }
            Ok(Some(embedded_vera::others(&list.read()?, &own_did)?))
        })
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })??;
        if let Some(devices) = devices {
            if let Err(error) = node.set_embedded_vera_devices(devices).await {
                tracing::debug!(
                    %error,
                    "live Vera roster refresh after relayed addresses did not apply yet"
                );
            }
        }
        Ok(())
    }

    /// Where this device stands.
    pub async fn standing(&self) -> Result<Standing> {
        use acp::RemotePolicies as _;
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let height = node
            .vera_acp()
            .and_then(|provider| provider.light_client_status().ok())
            .map_or(0, |status| status.height);
        let active = hosted.is_active().await;
        self.set_active(active);
        let device = self.device.public_key();
        let takeover_ready = !active
            && matches!(
                hosted.successor_voter(&device, height).await,
                Ok(Some(true))
            )
            && super::terms::takeover_transport_ready(hosted, &device)
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(%error, "could not check the successor's transport");
                    false
                });
        let certificate = if active {
            hosted.term_certificate().await.ok().flatten().map(Box::new)
        } else {
            None
        };
        Ok(Standing {
            active,
            height,
            takeover_ready,
            certificate,
        })
    }

    /// This device's voter key enrolment, valid until `expires_at`, for the
    /// account key to approve: its running node creates the key in its own
    /// directory and proves it holds it.
    pub async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> Result<vera_embedded::AdministrativeRequest> {
        self.node()?
            .embedded_vera()
            .ok_or(DocumentAcpError::Unavailable)?
            .voter_enrollment_request(expires_at)
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))
    }

    /// Where this device stands once a term switch in progress, such as the
    /// demotion of a device that started active in a superseded term, has
    /// finished.
    pub async fn settled_standing(&self) -> Result<Standing> {
        let _switching = self.switching.lock().await;
        self.standing().await
    }

    pub(crate) async fn is_incumbent(&self, key: &str) -> bool {
        let Ok(node) = self.node() else {
            return false;
        };
        let Some(hosted) = node.embedded_vera() else {
            return false;
        };
        incumbent_key(hosted)
            .await
            .is_ok_and(|holder| holder == key)
    }

    /// This device's approval of `change`, by its running node.
    pub async fn approve_term(
        &self,
        change: &TermChange,
    ) -> std::result::Result<DeviceApproval, ApprovalError> {
        let node = self
            .node()
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        let hosted = node
            .embedded_vera()
            .ok_or_else(|| ApprovalError::Unreached(Box::new(DocumentAcpError::Unavailable)))?;
        self.require_holder_transport(hosted, change).await?;
        hosted
            .approve_term(change)
            .await
            .map_err(ApprovalError::of_node)
    }

    async fn require_holder_transport(
        &self,
        hosted: &defra_node::EmbeddedVeraNode,
        change: &TermChange,
    ) -> std::result::Result<(), ApprovalError> {
        if hex::encode(change.holder.as_slice()) == self.own_key()
            && !super::terms::takeover_transport_ready(hosted, &self.device.public_key())
                .await
                .map_err(|error| ApprovalError::Unreached(Box::new(error)))?
        {
            return Err(ApprovalError::Refused(
                "the successor needs to restart to load its certified transport key".into(),
            ));
        }
        Ok(())
    }

    /// This device verifies the requested cut and forms its hybrid approval locally.
    pub async fn approve_hybrid_term(
        &self,
        change: &TermChange,
    ) -> std::result::Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        let node = self
            .node()
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        let hosted = node
            .embedded_vera()
            .ok_or_else(|| ApprovalError::Unreached(Box::new(DocumentAcpError::Unavailable)))?;
        self.require_holder_transport(hosted, change).await?;
        super::TermApprover::approve_hybrid_term(hosted, change).await
    }

    pub async fn hybrid_route(
        &self,
        challenge: [u8; 32],
    ) -> std::result::Result<vera_embedded::HybridRpcRoute, ApprovalError> {
        let node = self
            .node()
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        let hosted = node
            .embedded_vera()
            .ok_or_else(|| ApprovalError::Unreached(Box::new(DocumentAcpError::Unavailable)))?;
        hosted
            .announce_hybrid_rpc(challenge.into())
            .await
            .map_err(ApprovalError::of_node)
    }

    /// Evaluate a peer's `ApproveTerm` request from `sender_key` before asking
    /// Vera to sign: an outgoing active holder may always hand over, while
    /// another backup requesting an unplanned takeover is refused if this
    /// device still observes a fresh chain from the active validator.
    pub async fn approve_term_from_peer(
        &self,
        sender_key: &str,
        change: &TermChange,
    ) -> std::result::Result<DeviceApproval, ApprovalError> {
        self.admit_peer_approval(sender_key, change).await?;
        self.approve_term(change).await
    }

    pub async fn approve_hybrid_term_from_peer(
        &self,
        sender_key: &str,
        change: &TermChange,
    ) -> std::result::Result<vera_embedded::HybridDeviceApproval, ApprovalError> {
        self.admit_peer_approval(sender_key, change).await?;
        self.approve_hybrid_term(change).await
    }

    async fn admit_peer_approval(
        &self,
        sender_key: &str,
        change: &TermChange,
    ) -> std::result::Result<(), ApprovalError> {
        let node = self
            .node()
            .map_err(|error| ApprovalError::Unreached(Box::new(error)))?;
        let sender_is_active = self.is_incumbent(sender_key).await;
        let holder = hex::encode(change.holder.as_slice());
        if !super::device_channel::approval_names(
            holder == sender_key,
            holder == self.own_key(),
            sender_is_active,
            self.listed(&holder)
                .await
                .map_err(|error| ApprovalError::Unreached(Box::new(error)))?,
        ) {
            return Err(ApprovalError::Refused(
                "the sender cannot nominate this holder".into(),
            ));
        }
        if !sender_is_active
            && !super::autoswitch::is_chain_stale(
                &node,
                vera_node::EmbeddedConfig::HEARTBEAT.saturating_mul(3),
            )
        {
            return Err(ApprovalError::Refused(
                "the active device is still producing blocks".to_owned(),
            ));
        }
        Ok(())
    }

    /// Take the home over under `certificate`, which names this device.
    /// Idempotent when this device already installed the exact `certificate`.
    pub async fn take_over(
        &self,
        certificate: TermCertificate,
    ) -> std::result::Result<(), TakeOverError> {
        let node = self
            .node()
            .map_err(|error| TakeOverError::Unconfirmed(Box::new(error)))?;
        let _switching = self.switching.lock().await;
        let hosted = node.embedded_vera().ok_or_else(|| {
            TakeOverError::Refused("this device's Vera node is unavailable".into())
        })?;
        if hosted.is_active().await
            && matches!(
                hosted.term_certificate().await,
                Ok(Some(installed)) if installed.change == certificate.change
            )
        {
            self.set_active(true);
            return Ok(());
        }
        if !super::terms::takeover_transport_ready(hosted, &self.device.public_key())
            .await
            .map_err(|error| TakeOverError::Refused(error.to_string()))?
        {
            return Err(TakeOverError::Refused(
                "the successor needs to restart to load its certified transport key".into(),
            ));
        }
        match switch::take_over(&self.data, &node, certificate).await {
            Ok(()) => {
                self.set_active(true);
                Ok(())
            }
            Err(DocumentAcpError::MoveRefused(source)) => {
                Err(TakeOverError::Refused(source.to_string()))
            }
            Err(error) => Err(TakeOverError::Unconfirmed(Box::new(error))),
        }
    }

    /// Take over under the compact hybrid certificate. The local host obtains
    /// and verifies its evidence at the exact cut before accepting it.
    pub async fn take_over_hybrid(
        &self,
        certificate: vera_embedded::HybridTermCertificate,
    ) -> std::result::Result<(), TakeOverError> {
        let node = self
            .node()
            .map_err(|error| TakeOverError::Unconfirmed(Box::new(error)))?;
        let _switching = self.switching.lock().await;
        let hosted = node.embedded_vera().ok_or_else(|| {
            TakeOverError::Refused("this device's Vera node is unavailable".into())
        })?;
        if hosted.is_active().await
            && matches!(hosted.accepted_term_change().await, Ok(Some(installed)) if installed == certificate.change)
        {
            self.set_active(true);
            return Ok(());
        }
        if !super::terms::takeover_transport_ready(hosted, &self.device.public_key())
            .await
            .map_err(|error| TakeOverError::Refused(error.to_string()))?
        {
            return Err(TakeOverError::Refused(
                "the successor needs to restart to load its certified transport key".into(),
            ));
        }
        match switch::take_over_hybrid(&self.data, &node, certificate).await {
            Ok(()) => {
                self.set_active(true);
                Ok(())
            }
            Err(DocumentAcpError::MoveRefused(source)) => {
                Err(TakeOverError::Refused(source.to_string()))
            }
            Err(error) => Err(TakeOverError::Unconfirmed(Box::new(error))),
        }
    }

    pub async fn leave(&self, peers: &[Arc<dyn DevicePeer>]) -> Result<Moved> {
        self.leave_bounded(peers, None).await
    }

    pub async fn leave_bounded(
        &self,
        peers: &[Arc<dyn DevicePeer>],
        budget: Option<std::time::Duration>,
    ) -> Result<Moved> {
        let deadline = budget.map(|budget| nuclei::time::Instant::now() + budget);
        let _switching = match deadline {
            Some(deadline) => match nuclei::time::timeout_at(deadline, self.switching.lock()).await
            {
                Ok(guard) => guard,
                Err(_) => return Ok(Moved::Stayed),
            },
            None => self.switching.lock().await,
        };
        let standing = match deadline {
            Some(deadline) => match nuclei::time::timeout_at(deadline, self.standing()).await {
                Ok(standing) => standing?,
                Err(_) => return Ok(Moved::Stayed),
            },
            None => self.standing().await?,
        };
        if !standing.active {
            return Ok(Moved::Stayed);
        }
        let node = self.node()?;
        let remaining = deadline
            .map(|deadline| deadline.saturating_duration_since(nuclei::time::Instant::now()));
        if remaining.is_some_and(|remaining| remaining.is_zero()) {
            return Ok(Moved::Stayed);
        }
        let moved =
            super::autoswitch::leave_bounded(&self.data, &node, peers, None, remaining).await?;
        if matches!(moved, Moved::To(_)) {
            self.set_active(false);
        }
        Ok(moved)
    }

    pub async fn follow_demotion(
        &self,
        certificate: impl Into<vera_embedded::TermAuthorization>,
    ) -> Result<()> {
        let certificate = certificate.into();
        let _switching = self.switching.lock().await;
        let node = self.node()?;
        let term = certificate.change().term;
        switch::follow(&self.data, &node, certificate).await?;
        self.set_active(false);
        let data = self.data.clone();
        let _ =
            nuclei::task::spawn_blocking(move || super::role::clear_pending_handover(&data, term))
                .await;
        Ok(())
    }

    /// Surface and acknowledge any voided submissions that remained unread from
    /// an earlier demotion. Holds `switching` so it never races a concurrent
    /// demotion's report write.
    pub async fn report_pending_discarded(&self) {
        let _switching = self.switching.lock().await;
        let Ok(node) = self.node() else {
            return;
        };
        let Some(hosted) = node.embedded_vera() else {
            return;
        };
        match hosted.discarded().await {
            Ok(discarded) if !discarded.is_empty() => {
                switch::report_discarded(hosted, &discarded).await;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::debug!(%error, "could not inspect pending voided submissions");
            }
        }
    }

    /// If this device previously issued a handover certificate whose delivery
    /// was unconfirmed or interrupted by a crash, redeliver that exact
    /// certificate to its intended successor until confirmed or superseded.
    /// Holds `switching` so it never races initial delivery in [`leave`].
    pub async fn redeliver_pending_handover(&self, peers: &[Arc<dyn DevicePeer>]) -> Result<()> {
        let _switching = self.switching.lock().await;
        let data = self.data.clone();
        let path = data.join(DEPLOYMENT_RECORD);
        let Some(pending) =
            nuclei::task::spawn_blocking(move || super::role::pending_handover(&data))
                .join()
                .await
                .map_err(|source| DocumentAcpError::Inspect {
                    path,
                    source: std::io::Error::other(source.to_string()),
                })??
        else {
            return Ok(());
        };
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        if let Ok(current_term) = hosted.term().await {
            if current_term > pending.term {
                let data = self.data.clone();
                let _ = nuclei::task::spawn_blocking(move || {
                    super::role::clear_pending_handover(&data, current_term)
                })
                .await;
                return Ok(());
            }
        }
        let Some(target) = peers.iter().find(|peer| peer.key() == pending.holder) else {
            return Ok(());
        };
        let mut certificate: vera_embedded::TermAuthorization =
            serde_json::from_value(pending.certificate)
                .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
        if certificate.change().term != pending.term
            || hex::encode(certificate.change().holder.as_slice()) != pending.holder
        {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        let hybrid = matches!(certificate, vera_embedded::TermAuthorization::Hybrid(_));
        let delivered =
            if !hybrid && matches!(target.standing().await, Ok(standing) if standing.active) {
                Ok(())
            } else {
                super::hybrid_switch::deliver(target.as_ref(), &certificate).await
            };
        match delivered {
            Ok(()) => {
                if hybrid {
                    let was_active = hosted.is_active().await;
                    if was_active || hosted.hybrid_rpc().is_some() {
                        let route = super::hybrid_switch::follow_route(
                            hosted,
                            target.as_ref(),
                            &mut certificate,
                        )
                        .await;
                        if was_active || route.is_ok() {
                            let data = self.data.clone();
                            let holder = pending.holder.clone();
                            let active = nuclei::task::spawn_blocking(move || {
                                switch::address_of(&data, &holder)
                            })
                            .await?;
                            switch::follow_begun(&self.data, &node, certificate, active, false)
                                .await?;
                            self.set_active(false);
                        }
                        route?;
                    }
                }
                let data = self.data.clone();
                let term = pending.term;
                let _ = nuclei::task::spawn_blocking(move || {
                    super::role::clear_pending_handover(&data, term)
                })
                .await;
                tracing::info!(
                    holder = %pending.holder,
                    term = pending.term,
                    "redelivered pending handover certificate to successor"
                );
            }
            Err(TakeOverError::Refused(reason)) if hybrid => {
                tracing::warn!(%reason, "retaining the pending handover until its certified term is reconciled");
            }
            Err(TakeOverError::Refused(reason)) => {
                tracing::warn!(
                    holder = %pending.holder,
                    term = pending.term,
                    %reason,
                    "successor refused redelivered handover certificate; clearing stale pending handover"
                );
                let data = self.data.clone();
                let term = pending.term;
                let _ = nuclei::task::spawn_blocking(move || {
                    super::role::clear_pending_handover(&data, term)
                })
                .await;
            }
            Err(error @ TakeOverError::Unconfirmed(_)) => {
                tracing::debug!(
                    holder = %pending.holder,
                    term = pending.term,
                    %error,
                    "pending handover certificate redelivery still unconfirmed"
                );
            }
        }
        Ok(())
    }

    pub(crate) async fn probe_for_switch(
        &self,
        active: Option<&dyn DevicePeer>,
        backups: &[Arc<dyn DevicePeer>],
        freshness: std::time::Duration,
    ) -> Result<Moved> {
        let _switching = self.switching.lock().await;
        if backups.is_empty() {
            return Ok(Moved::Stayed);
        }
        let node = self.node()?;
        let Some(active) = active else {
            // Missing a route is never evidence that the holder is gone.
            if !node
                .embedded_vera()
                .ok_or(DocumentAcpError::Unavailable)?
                .is_active()
                .await
            {
                super::autoswitch::probe_backups(&self.data, &node, backups, freshness).await?;
            }
            return Ok(Moved::Stayed);
        };
        if self.active_peer_key().await?.as_deref() != Some(active.key()) {
            return Ok(Moved::Stayed);
        }
        let result = super::take_over_when_gone(
            &self.data,
            &node,
            &self.key,
            Some(active),
            backups,
            None,
            freshness,
        )
        .await;
        match result {
            Ok(moved @ Moved::To(_)) => {
                self.set_active(true);
                Ok(moved)
            }
            Err(DocumentAcpError::MoveNeedsAccount) => Ok(Moved::Stayed),
            other => other,
        }
    }
}

async fn incumbent_key(hosted: &vera_embedded::HostedNode) -> Result<String> {
    let change = hosted
        .accepted_term_change()
        .await
        .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
    match change {
        Some(change) => Ok(hex::encode(change.holder.as_slice())),
        None => hosted
            .home_trust_root()
            .map(|root| hex::encode(root.creator))
            .map_err(|source| DocumentAcpError::NotMoved(Box::new(source))),
    }
}

fn letter_digest(letter: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(LETTER_DOMAIN)
        .chain_update(letter)
        .finalize()
        .into()
}

/// The transport key of the device whose key's seed is `seed` and its
/// signature of `letter`, both in hexadecimal.
pub fn sign_letter(seed: &[u8; 32], letter: &[u8]) -> (String, String) {
    let (key, signature) = vera_crypto::actor::ed25519_sign_digest(seed, &letter_digest(letter));
    (hex::encode(key), hex::encode(signature))
}

/// Whether `signature` (hexadecimal) is the signature of `letter` by the
/// device with transport key `key` (hexadecimal).
pub fn signed_by(key: &str, letter: &[u8], signature: &str) -> bool {
    let (Some(key), Some(signature)) = (
        hex::decode(key)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok()),
        hex::decode(signature).ok(),
    ) else {
        return false;
    };
    vera_crypto::actor::ed25519_did(&key).is_ok_and(|did| {
        vera_crypto::actor::verify_digest(&did, &letter_digest(letter), &signature).is_ok()
    })
}

/// A device of the account that this one can ask over the channel between
/// them.
#[async_trait::async_trait]
pub trait DevicePeer: super::TermApprover {
    /// The device's transport key, as the home's state lists it.
    fn key(&self) -> &str;

    /// Where the device stands, or why it did not say.
    async fn standing(&self) -> std::result::Result<Standing, ApprovalError>;

    /// The device's voter key enrolment, valid until `expires_at`, for
    /// the account key to approve.
    async fn voter_enrollment(
        &self,
        expires_at: u64,
    ) -> std::result::Result<vera_embedded::AdministrativeRequest, ApprovalError>;

    /// Request proof of possession of this peer's device-local hybrid transport key.
    async fn transport_enrollment(
        &self,
        _context: vera_embedded::DeviceTransportEnrollmentContext,
        _retained: Option<[u8; 32]>,
    ) -> std::result::Result<StagedDeviceTransport, ApprovalError> {
        Err(ApprovalError::Refused(
            "hybrid transport enrollment is unavailable".into(),
        ))
    }

    /// Deliver certified transport evidence for this peer to verify and persist.
    async fn install_transport_binding(
        &self,
        _context: vera_embedded::DeviceTransportEnrollmentContext,
        _evidence: vera_embedded::DeviceTransportEvidence,
    ) -> std::result::Result<(), ApprovalError> {
        Err(ApprovalError::Refused(
            "hybrid transport installation is unavailable".into(),
        ))
    }

    /// Have the device take the home over under `certificate`, which names
    /// it.
    async fn take_over(
        &self,
        certificate: &TermCertificate,
    ) -> std::result::Result<(), TakeOverError>;

    async fn take_over_hybrid(
        &self,
        _certificate: &vera_embedded::HybridTermCertificate,
    ) -> std::result::Result<(), TakeOverError> {
        Err(TakeOverError::Refused(
            "hybrid takeover is unavailable".into(),
        ))
    }

    async fn hybrid_route(
        &self,
        _challenge: [u8; 32],
    ) -> std::result::Result<vera_embedded::HybridRpcRoute, ApprovalError> {
        Err(ApprovalError::Refused(
            "hybrid RPC routing is unavailable".into(),
        ))
    }
}
