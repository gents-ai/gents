//! What this device of a shared home does for the account's other devices
//! that reach it over the channel between them (`DeviceChannel` in the Lean
//! model): it signs its letters with its transport key, tells which keys
//! the home's state lists, and answers where it stands, approves a term
//! change and takes the home over. The channel itself, the letters and their
//! transport, belong to the peer layer above.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, Weak};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use tokio::sync::Mutex;
use vera_embedded::{DeviceApproval, DeviceKey, HostError, TermCertificate, TermChange};

use super::device_state::{key_bytes, membership_changes, record_of, StateRecord};
use super::devices::DeviceList;
use super::{
    embedded_vera, recorded_deployment, recorded_devices, switch, DocumentAcpError, HomeDevice,
    Moved, Result, SharedDevice, VeraConnection,
};
use crate::local::store_key::StoreKey;

mod account_recovery;
mod removal;
pub use account_recovery::{AccountRecoveryApproval, AccountRecoveryProposal};
pub use removal::{DeviceRemovalApproval, DeviceRemovalProposal};

/// Every letter between the account's devices is signed under this domain,
/// so a transport key's signature of a letter is never one of anything else
/// the key signs, such as a term change.
const LETTER_DOMAIN: &[u8] = b"gents device channel letter v1\0";

/// Where a device of the home stands, as it tells another.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Standing {
    /// Whether its node validates the home.
    pub active: bool,
    /// The height of the newest block its node verified.
    pub height: u64,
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
    pub fn of_node(error: HostError) -> Self {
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
    switching: Arc<Mutex<()>>,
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
        let (device, _) = embedded_vera::held(data, key)?;
        Ok(Some(Self {
            data: data.to_path_buf(),
            key: key.duplicate(),
            device,
            home: deployment.consensus_key,
            node: OnceLock::new(),
            switching: Arc::default(),
        }))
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

    pub fn pairing_data(&self, caller: &identity::Did) -> Result<(&Path, String)> {
        let deployment = recorded_deployment(&self.data)?.ok_or(DocumentAcpError::NotShared)?;
        if deployment.connection.shared_account() != Some(caller) {
            return Err(DocumentAcpError::MoveNeedsAccount);
        }
        if deployment.pending.is_some() {
            return Err(DocumentAcpError::HomeMoving);
        }
        if !matches!(
            deployment.connection,
            super::VeraConnection::Shared {
                device: super::SharedDevice::Active,
                ..
            }
        ) {
            return Err(DocumentAcpError::NotActive);
        }
        let scope = deployment
            .transport
            .filter(|scope| &scope.account == caller)
            .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
        Ok((&self.data, scope.group))
    }

    pub fn pairing_started(
        &self,
        request: &gents_protocol::enrollment::EnrollmentRequestRecord,
    ) -> Result<bool> {
        super::has_pairing_journal(&self.data, request)
    }

    /// The home the letters of its devices name: its deployment's consensus
    /// key.
    pub fn home(&self) -> &str {
        &self.home
    }

    /// This device's transport key, as the home's state lists it.
    pub fn own_key(&self) -> String {
        embedded_vera::transport_key(&self.device)
    }

    pub async fn listed_peers_with_addresses(&self) -> Result<Vec<HomeDevice>> {
        let node = self.node()?;
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let state = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        let own = self.own_key();
        let mut peers = Vec::new();
        for device in recorded_devices(&self.data)? {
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
        if hosted.is_active().await || super::node_provider_time(&node).is_none() {
            return Ok(None);
        }
        let Some(deployment) = recorded_deployment(&self.data)? else {
            return Ok(None);
        };
        let VeraConnection::Shared {
            device: SharedDevice::Backup { active },
            ..
        } = deployment.connection
        else {
            return Ok(None);
        };
        if deployment.pending.is_some() {
            return Ok(None);
        }
        let certificate = hosted
            .term_certificate()
            .await
            .map_err(|source| DocumentAcpError::NotMoved(Box::new(source)))?;
        if let Some(certificate) = certificate {
            return Ok(Some(switch::holder_of(&certificate)));
        }
        let mut matching = deployment
            .devices
            .into_iter()
            .filter(|device| device.address == active);
        Ok(match (matching.next(), matching.next()) {
            (Some(device), None) => Some(device.key),
            _ => None,
        })
    }

    /// This device's signature of `letter`, in hexadecimal.
    pub fn sign(&self, letter: &[u8]) -> String {
        let seed = self.device.encode();
        let seed: [u8; 32] = seed.as_slice().try_into().expect("a 32-byte seed");
        sign_letter(&seed, letter).1
    }

    /// Whether the home's state lists the device with transport key `key`
    /// and has not removed it.
    pub async fn listed(&self, key: &str) -> bool {
        let Ok(node) = self.node() else {
            return false;
        };
        let Some(hosted) = node.embedded_vera() else {
            return false;
        };
        let Some(key) = hex::decode(key)
            .ok()
            .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
        else {
            return false;
        };
        match hosted.devices().await {
            Ok(state) => record_of(Some(&state), &key) == StateRecord::Listed,
            Err(_) => false,
        }
    }

    pub async fn refresh_peer_address(
        &self,
        key: String,
        address: String,
        written: u64,
        matches_enrolled_peer: impl FnOnce(&str) -> bool + Send + 'static,
    ) -> Result<()> {
        let node = self.node()?;
        let switching = self.switching.clone().lock_owned().await;
        let membership = membership_changes(&node).0.clone().lock_owned().await;
        let listed = key != self.own_key() && self.listed(&key).await;
        let data = self.data.clone();
        tokio::task::spawn_blocking(move || {
            let (_switching, _membership) = (switching, membership);
            DeviceList::of(&data).refresh_peer_address(
                &key,
                listed,
                address,
                written,
                matches_enrolled_peer,
            )
        })
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path: self.data.join(super::DEPLOYMENT_RECORD),
            source: std::io::Error::other(source),
        })?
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
        Ok(Standing {
            active: hosted.is_active().await,
            height,
        })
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
        hosted
            .approve_term(change)
            .await
            .map_err(ApprovalError::of_node)
    }

    /// Take the home over under `certificate`, which names this device.
    pub async fn take_over(
        &self,
        certificate: TermCertificate,
    ) -> std::result::Result<(), TakeOverError> {
        let node = self
            .node()
            .map_err(|error| TakeOverError::Unconfirmed(Box::new(error)))?;
        let _switching = self.switching.lock().await;
        match switch::take_over(&self.data, &node, &self.key, certificate).await {
            Ok(()) => Ok(()),
            Err(DocumentAcpError::MoveRefused(source)) => {
                Err(TakeOverError::Refused(source.to_string()))
            }
            Err(error) => Err(TakeOverError::Unconfirmed(Box::new(error))),
        }
    }

    pub async fn leave(&self, peers: &[Arc<dyn DevicePeer>]) -> Result<Moved> {
        let _switching = self.switching.lock().await;
        if !self.standing().await?.active {
            return Ok(Moved::Stayed);
        }
        let node = self.node()?;
        super::leave(&self.data, &node, peers, None).await
    }

    pub async fn follow_demotion(&self, certificate: TermCertificate) -> Result<()> {
        let _switching = self.switching.lock().await;
        let node = self.node()?;
        switch::follow(&self.data, &node, certificate).await?;
        Ok(())
    }

    pub async fn take_over_if_active_gone(
        &self,
        active: &dyn DevicePeer,
        backups: &[Arc<dyn DevicePeer>],
    ) -> Result<Moved> {
        let _switching = self.switching.lock().await;
        if backups.is_empty() || self.active_peer_key().await?.as_deref() != Some(active.key()) {
            return Ok(Moved::Stayed);
        }
        let node = self.node()?;
        let result = super::take_over_when_gone(
            &self.data,
            &node,
            &self.key,
            Some(active),
            backups,
            None,
            vera_node::EmbeddedConfig::HEARTBEAT.saturating_mul(3),
        )
        .await;
        match result {
            Err(DocumentAcpError::MoveNeedsAccount) => Ok(Moved::Stayed),
            other => other,
        }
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

    /// Have the device take the home over under `certificate`, which names
    /// it.
    async fn take_over(
        &self,
        certificate: &TermCertificate,
    ) -> std::result::Result<(), TakeOverError>;
}
