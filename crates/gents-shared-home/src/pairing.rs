//! Pairing a device with a shared home: the active device gives the joining
//! device its device key, the home's genesis record, the home's device list
//! and where to reach the active device, and the joining device creates its
//! home from them (`initialize_paired`, from
//! [`paired_home`]) and starts as a backup.
//!
//! No signing material of the home travels: the genesis record is public,
//! and the joining device votes under the voter key its own node generates,
//! which the account enrols once the device follows the home
//! (`complete_pairing`). The joining device's transport key is
//! generated on the active device, so it exists on both devices until the
//! pairing ends; the active device keeps no copy: it lists only the key's
//! public half, and the private half leaves with the [`Pairing`] and is
//! erased when that is dropped.
//!
//! The active device holds the account's key, through the account's own
//! client ([`pair_device`]'s `owner`): it registers the joining device's
//! Node and admits the device to the account's device group, as admitting a
//! device by hand does, and the pairing carries that account-signed
//! registration and the transport scope it defines. The joining device
//! checks the registration against the account and its own Node before it
//! keeps it, and every later open of its home checks it again. A device
//! whose client does not hold the account's key cannot pair another.
//!
//! The active device seals a [`Pairing`] to the one-time key the joining
//! device names in its enrolment request ([`seal_pairing`]), and the
//! approval carries it; the joining device opens it ([`open_pairing`]). The
//! pairing's only encoding is the one sealed there.
//!
//! The active device lists the joining device in the home's stored list,
//! has its running node admit it (`device_sync`), and has the account list
//! its transport key in the deployment's state (`device_state`), which the
//! devices' approvals of a later switch count by; it does not restart.
//! The joining device dials the active device where the active device lists
//! itself: the address its node's listener bound, or the one its host states
//! it is dialed at instead (`reach`).
//!
//! Limits of this step:
//! - A shared home listens on loopback unless its host states an interface.
//!   The joining device states where it listens in its signed request.
//! - Each device keeps its own address book. The joining device gets the
//!   whole list in its pairing and the active device updates its own; a
//!   backup paired earlier learns of the new device only from the state,
//!   without its address, and only a backup learns, from its active device,
//!   that the active device's address changed.

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use futures::FutureExt as _;
use gents_protocol::enrollment::{decode_listen_address, decode_offer, EnrollmentRequestRecord};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use gents_store::local::backend_protection::{
    BackendProtectionError, FreshBackendStore, PairedDeployment,
};
use gents_store::local::document_acp::{
    embedded_vera, recorded_deployment, vera_dir, Deployment, DevicePart, DocumentAcpError,
    HomeDevice, Membership, PendingPairingGrant, SharedDevice, VeraConnection, DEPLOYMENT_RECORD,
};
use gents_store::local::store_key::StoreKey;
use gents_store::schema::catalog::SharedTransportHome;
use vera_embedded::{DeviceChange, DeviceKey};

use super::device_state;
use super::{device_sync, reach, Result};
use gents_store::local::document_acp::administration::AdministerNext;

mod encoding;
mod sealed;

pub use sealed::{open_pairing, seal_pairing, PairingKey};

/// What a device asking to join a shared home tells its active device in
/// its signed enrolment request.
#[derive(Debug, Clone, PartialEq, Eq)]
struct JoiningDevice {
    /// The joining device's Node identity.
    node: String,
    /// Where the joining device's node will listen.
    listen: SocketAddr,
}

impl JoiningDevice {
    fn from_request(request: &EnrollmentRequestRecord) -> Result<Self> {
        let listen = request
            .candidate_listen
            .as_deref()
            .ok_or(DocumentAcpError::PairingWithoutAddress)?;
        Ok(Self {
            node: request.candidate_did.clone(),
            listen: decode_listen_address(listen).ok_or(DocumentAcpError::PairingWithoutAddress)?,
        })
    }
}

/// What the active device gives a device it pairs with: everything the
/// device needs to follow the home. It holds the device's private transport
/// key, which is erased when it is dropped, and none of the home's signing
/// material.
pub struct Pairing {
    account: identity::Did,
    consensus_key: String,
    device: DeviceKey,
    /// The home's genesis record.
    record: Vec<u8>,
    devices: Vec<HomeDevice>,
    active: SocketAddr,
    /// The account-signed registration of the joining device's Node.
    registration: serde_json::Value,
    /// The account, device group and Nodes the joining device publishes
    /// under.
    transport: SharedTransportHome,
}

impl std::fmt::Debug for Pairing {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Pairing")
            .field("account", &self.account)
            .field("consensus_key", &self.consensus_key)
            .field("device", &embedded_vera::transport_key(&self.device))
            .field("devices", &self.devices)
            .field("active", &self.active)
            .field("transport", &self.transport)
            .finish_non_exhaustive()
    }
}

impl Pairing {
    /// The device list the pairing carries, the joining device included.
    pub fn devices(&self) -> &[HomeDevice] {
        &self.devices
    }

    /// The transport key the joining device is listed under.
    pub fn device_key(&self) -> String {
        embedded_vera::transport_key(&self.device)
    }

    /// Where the joining device reaches the active device.
    pub fn active(&self) -> SocketAddr {
        self.active
    }

    /// The account whose home the pairing joins.
    pub fn account(&self) -> &identity::Did {
        &self.account
    }

    /// The home this pairing joins, as named in device-channel letters.
    pub fn consensus_key(&self) -> &str {
        &self.consensus_key
    }

    /// The Node document the account registered for the joining device.
    pub fn device_node(&self) -> &str {
        &self.transport.device_node
    }

    /// The account-signed registration of the joining device's Node, which
    /// must name `node` and be signed by the pairing's account, and register
    /// the Node document its transport scope names.
    pub(crate) fn verified_registration(&self, node: &str) -> Result<()> {
        let device =
            identity::Did::new(node).map_err(|_| DocumentAcpError::PairingNotRegistered)?;
        if self.transport.account != self.account {
            return Err(DocumentAcpError::PairingNotRegistered);
        }
        let registered = gents_store::config_client::verified_publisher_node(
            self.registration.clone(),
            &device,
            &self.account,
        )
        .map_err(|_| DocumentAcpError::PairingNotRegistered)?;
        if registered != self.transport.device_node {
            return Err(DocumentAcpError::PairingNotRegistered);
        }
        Ok(())
    }
}

/// On the active device of the shared home at `data`, whose running node is
/// `node`: generate a device key for the candidate of `request`, list it as a
/// backup at the address the request names, have `node` admit it while it
/// runs, and return what the joining device needs. The joining device dials
/// the active device where the home lists it.
///
/// `owner` is the account's own client, holding the account's key: it
/// registers the joining device's Node and admits the device to the
/// account's device group as `set_shared_device_membership` does, and signs
/// the registration the pairing carries. A device whose client does not hold
/// the account's key is refused before anything changes.
///
/// `request` must be the verified pending request the pairing answers; a
/// request that names no address to reach its device is refused before
/// anything changes.
///
/// The device is listed before `node` is asked to admit it, and `node` is
/// asked until it answers, also when this call is dropped meanwhile. If
/// `node` refuses the new list or stops, the device is taken off the list
/// again; its Node registration and group membership stay, and pairing the
/// device again reuses them and replaces an entry an earlier pairing of the
/// device left.
pub async fn pair_device(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    request: &EnrollmentRequestRecord,
) -> Result<Pairing> {
    let (data, node, owner, request) = (
        data.to_owned(),
        node.clone(),
        owner.clone(),
        request.clone(),
    );
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome = async move {
            let changes = device_state::membership_changes(&node);
            let _changing = changes.0.lock().await;
            let (pairing, rollback) =
                pair_device_inner(&data, &node, &owner, &request, embedded_vera::new_device()?)
                    .await?;
            device_state::remove_replaced(&node, &owner, &rollback.account, &rollback.listed).await;
            complete_when_reached(&node, &owner, &rollback);
            Ok::<_, DocumentAcpError>(pairing)
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    let pairing = done_rx.await.map_err(|_| {
        DocumentAcpError::NotPaired(Box::new(std::io::Error::other(
            "pairing task did not complete",
        )))
    })??;
    Ok(pairing)
}

/// Finish admitting the backup's own validator keys once it has joined and
/// can answer the channel. The account authority is supplied by the pairing
/// client, and never written to the home's store.
pub async fn complete_pairing(
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    account: &identity::Did,
    desk: &super::HomeDesk,
    device: &dyn super::DevicePeer,
) -> Result<gents_store::local::document_acp::device_transport::StagedDeviceTransport> {
    let changes = device_state::membership_changes(node);
    let _changing = changes.0.lock().await;
    if !desk.listed(device.key()).await? {
        return Err(DocumentAcpError::DevicesDamaged);
    }
    complete_pairing_locked(
        node,
        owner,
        account,
        desk,
        device,
        device_state::now() + device_state::REQUEST_LIFETIME.as_secs(),
    )
    .await
}

async fn complete_pairing_locked(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    desk: &super::HomeDesk,
    device: &dyn super::DevicePeer,
    expires_at: u64,
) -> Result<gents_store::local::document_acp::device_transport::StagedDeviceTransport> {
    super::device_transport::enroll_local_validator_transport_until(
        node, owner, account, desk, expires_at,
    )
    .await?;
    let staged = super::device_transport::enroll_validator_transport_until(
        node, owner, account, device, expires_at,
    )
    .await?;
    super::voter::enroll_voter_until(node, owner, account, device, expires_at).await?;
    device_state::clear_pairing_grant(desk.data_path(), device.key()).await?;
    Ok(staged)
}

/// The joining device can only create its home after the pairing is returned.
/// Keep the account's existing authority within the bounded pairing window to
/// finish its enrollment when the device starts answering.
fn complete_when_reached(
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    rollback: &PairedRollback,
) {
    let Some(desk) = gents_store::node_extension::attached::<super::HomeDesk>(node) else {
        return;
    };
    let node = Arc::downgrade(node);
    let owner = owner.clone();
    let account = rollback.account.clone();
    let key = rollback.key.clone();
    nuclei::spawn(async move {
        let deadline = std::time::Instant::now() + device_state::REQUEST_LIFETIME;
        let expires_at = device_state::now() + device_state::REQUEST_LIFETIME.as_secs();
        let task = async {
            let mut probe = nuclei::time::interval(std::time::Duration::from_secs(2));
            loop {
                if std::time::Instant::now() >= deadline {
                    tracing::warn!(%key, "paired validator enrollment did not finish within the pairing window");
                    return;
                }
                probe.tick().await;
                let Some(node) = node.upgrade() else { return; };
                if node.is_shutdown() {
                    return;
                }
                match desk.standing().await {
                    Ok(standing) if !standing.active => return,
                    Ok(_) => {}
                    Err(_) => continue,
                }
                match desk.listed(&key).await {
                    Ok(false) => return,
                    Ok(true) => {}
                    Err(error) => {
                        tracing::debug!(%error, %key, "the home could not verify paired device membership");
                        continue;
                    }
                }
                let Ok(peers) = desk.listed_peers_with_addresses().await else { continue; };
                let Some(address) = peers.into_iter().find(|device| device.key == key).and_then(|device| device.peer_address) else { continue; };
                let peer = super::device_channel::RemoteDevice::new(&node, desk.clone(), key.clone(), address);
                use super::DevicePeer as _;
                if peer.standing().await.is_err() {
                    continue;
                }
                let changes = device_state::membership_changes(&node);
                let _changing = changes.0.lock().await;
                match desk.listed(&key).await {
                    Ok(false) => return,
                    Ok(true) => {}
                    Err(error) => {
                        tracing::debug!(%error, %key, "the home could not verify paired device membership");
                        continue;
                    }
                }
                if std::time::Instant::now() >= deadline {
                    return;
                }
                match nuclei::time::timeout_at(deadline, complete_pairing_locked(&node, &owner, &account, &desk, &peer, expires_at)).await {
                    Ok(Ok(_)) | Err(_) => return,
                    Ok(Err(error)) => tracing::debug!(%error, %key, "paired validator enrollment has not settled"),
                }
            }
        };
        task.await;
    }).detach();
}

struct PairedRollback {
    account: identity::Did,
    key: String,
    device_key: vera_embedded::PublicKey,
    listed: HomeDevice,
    previous: Option<HomeDevice>,
}

async fn pair_device_inner(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    request: &EnrollmentRequestRecord,
    device: DeviceKey,
) -> Result<(Pairing, PairedRollback)> {
    let joining = JoiningDevice::from_request(request)?;
    let record = super::switch::run_blocking_record(data, recorded_deployment)
        .await?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing {
            path: data.join(DEPLOYMENT_RECORD),
        })?;
    if record.pending_device_add.is_some() {
        return Err(DocumentAcpError::DevicesChangeUnconfirmed);
    }
    let account = match &record.connection {
        VeraConnection::Shared {
            account,
            device: SharedDevice::Active,
        } => account.clone(),
        VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        } => return Err(DocumentAcpError::NotActive),
        VeraConnection::Shared {
            device: SharedDevice::ExternalHost { .. } | SharedDevice::ExternalFollower { .. },
            ..
        } => return Err(DocumentAcpError::OnExternalCluster),
        VeraConnection::Solo { .. } => return Err(DocumentAcpError::NotShared),
    };
    let scope = record
        .transport
        .clone()
        .filter(|scope| scope.account == account)
        .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    if !owner.signs_as_account(&account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?
        .to_owned();
    if joining.node == own {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let active_peer_address = pairing_peer_address(request, &own)?;
    let peer_address = active_peer_address
        .as_ref()
        .map(|_| request.candidate_ticket.clone());
    let existing_devices = device_sync::read_devices(data).await?;
    let active = existing_devices
        .iter()
        .find(|listed| listed.node == own)
        .map(|listed| listed.address)
        .or_else(|| record.listed_at())
        .ok_or(DocumentAcpError::DevicesDamaged)?;
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    // Always enforce the 3-device cap against Vera's authoritative finalized
    // device set (failing closed if unreadable), never against only the local
    // address book.
    let listed_in_state = hosted
        .devices()
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?
        .listed()
        .count();
    if !super::devices::can_admit_device(listed_in_state, false) {
        return Err(DocumentAcpError::TooManyDevices);
    }
    let candidate =
        identity::Did::new(&joining.node).map_err(|_| DocumentAcpError::PairingMismatch)?;
    let genesis = hosted.record().to_vec();
    let key = embedded_vera::transport_key(&device);
    let replaced = replaced_keys(existing_devices, &joining.node, &key);
    let listed_device = HomeDevice {
        key: key.clone(),
        address: joining.listen,
        peer_address,
        peer_address_written: None,
        node: joining.node,
        node_document: None,
        part: DevicePart::Backup,
        hub: None,
        replaced,
    };
    // Durably bind the pairing's candidate to its unique key before granting
    // ACP membership. A pending record alone cannot prove that it granted it.
    let (_, previous) = admit_with_previous(
        data,
        node,
        owner,
        &account,
        device.public_key(),
        active_peer_address,
        listed_device.clone(),
    )
    .await?;
    let mut rollback = PairedRollback {
        account: account.clone(),
        key,
        device_key: device.public_key(),
        listed: listed_device,
        previous,
    };
    let grant = async {
        device_state::record_pairing_grant(
            data,
            PendingPairingGrant {
                operation: rand::random(),
                key: rollback.key.clone(),
                candidate: candidate.clone(),
                group: scope.group.clone(),
            },
        )
        .await?;
        let device_node = owner
            .set_shared_device_membership(&scope.group, &candidate, true)
            .await
            .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
        let key = rollback.key.clone();
        let document = device_node.clone();
        device_sync::with_devices(data, move |book| book.register_node(&key, document)).await?;
        let registration = owner
            .device_registration_evidence(&candidate, &device_node)
            .await
            .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
        Ok::<_, DocumentAcpError>((device_node, registration))
    }
    .await;
    let (device_node, registration) = match grant {
        Ok(grant) => grant,
        Err(error) => {
            rollback_failed_pairing(data, node, owner, rollback).await;
            return Err(error);
        }
    };
    rollback.listed.node_document = Some(device_node.clone());
    let transport = SharedTransportHome {
        account: account.clone(),
        group: scope.group,
        host_node: scope.host_node,
        device_node,
    };
    let devices = device_sync::read_devices(data).await?;
    Ok((
        Pairing {
            account: account.clone(),
            consensus_key: record.consensus_key,
            device,
            record: genesis,
            devices,
            active,
            registration,
            transport,
        },
        rollback,
    ))
}

/// Pair the joining device named by `request` and immediately seal the
/// resulting pairing to the request's hybrid sealing keys. Validates the
/// request's sealing keys and active admin identity before granting group
/// membership or mutating the home's Vera device list, and rolls back newly
/// introduced device-list and membership grants if sealing fails.
pub async fn pair_and_seal_device(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    request: &EnrollmentRequestRecord,
) -> Result<String> {
    pair_and_seal_device_with_key(data, node, owner, request, embedded_vera::new_device()?).await
}

/// Pair with the transport key reserved by the caller's durable pending
/// record, so interrupted delivery can be reconciled against that exact key.
pub async fn pair_and_seal_device_with_key(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    request: &EnrollmentRequestRecord,
    device: DeviceKey,
) -> Result<String> {
    sealed::validate_sealing_request(request)?;
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    if request.admin_did != own {
        return Err(DocumentAcpError::PairingNotFromActive);
    }
    let (data, node, owner, request) = (
        data.to_owned(),
        node.clone(),
        owner.clone(),
        request.clone(),
    );
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome = async move {
            let changes = device_state::membership_changes(&node);
            let _changing = changes.0.lock().await;
            let (pairing, rollback) =
                pair_device_inner(&data, &node, &owner, &request, device).await?;
            match seal_pairing(pairing, &request) {
                Ok(sealed) => {
                    device_state::remove_replaced(
                        &node,
                        &owner,
                        &rollback.account,
                        &rollback.listed,
                    )
                    .await;
                    complete_when_reached(&node, &owner, &rollback);
                    Ok(sealed)
                }
                Err(error) => {
                    rollback_failed_pairing(&data, &node, &owner, rollback).await;
                    Err(error)
                }
            }
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx.await.map_err(|_| {
        DocumentAcpError::NotPaired(Box::new(std::io::Error::other(
            "pairing task did not complete",
        )))
    })?
}

fn pairing_peer_address(request: &EnrollmentRequestRecord, own: &str) -> Result<Option<String>> {
    let Ok(offer) = decode_offer(&request.offer_token) else {
        return Ok(None);
    };
    request
        .validate_against_offer(&offer)
        .map_err(|_| DocumentAcpError::PairingMismatch)?;
    if offer.owner_node_did != own {
        return Err(DocumentAcpError::PairingMismatch);
    }
    Ok(Some(offer.server_ticket))
}

/// Earlier transport keys issued to the same Node.
fn replaced_keys(devices: Vec<HomeDevice>, node: &str, key: &str) -> Vec<String> {
    let Some(earlier) = devices.into_iter().find(|listed| listed.node == node) else {
        return Vec::new();
    };
    let mut replaced = earlier.replaced;
    replaced.push(earlier.key);
    replaced.retain(|replaced| replaced != key);
    replaced.dedup();
    replaced
}

/// List `device` in the shared home at `data`, have its running `node`
/// admit it, have `account`, through its own client `owner`, list its
/// transport `key` in the deployment's state, and return the home's list
/// alongside any replaced entry. The work goes on when the caller is dropped.
/// A list the node refuses, or a listing the deployment refuses, restores any
/// replaced entry (or withdraws the device); a listing that may have applied
/// leaves it stored, and the next start admits it.
async fn admit_with_previous(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    account: &identity::Did,
    key: vera_embedded::PublicKey,
    active_peer_address: Option<String>,
    device: HomeDevice,
) -> Result<(Vec<HomeDevice>, Option<HomeDevice>)> {
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    if let Some(address) = active_peer_address {
        let node = own.to_owned();
        device_sync::with_devices(data, move |book| book.remember_peer_address(&node, address))
            .await?;
    }
    let stored = device.key.clone();
    let (devices, previous) = device_sync::admit_with_previous(data, own, device, |devices| {
        node.set_embedded_vera_devices(devices)
    })
    .await?;
    match device_state::add_paired_device(data, node, owner, account, key).await {
        Ok(()) => Ok((devices, previous)),
        Err(unsettled) => {
            if unsettled.next == AdministerNext::Withdraw {
                device_sync::rollback(data, own, stored, previous, |devices| {
                    node.set_embedded_vera_devices(devices)
                })
                .await?;
            }
            Err(unsettled.error)
        }
    }
}

async fn rollback_failed_pairing(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    rollback: PairedRollback,
) {
    // Keep the pairing's address entry until both removals settle. It is
    // needed to retry reconciliation even after a crash or lost receipt.
    if let Err(unsettled) = device_state::change(
        node,
        owner,
        &rollback.account,
        DeviceChange::Remove(rollback.device_key),
    )
    .await
    {
        tracing::warn!(error = %unsettled.error, key = %rollback.key, "paired key removal did not settle");
        return;
    }
    if let Err(error) = device_state::confirm_pairing_grant_absent(data, &rollback.key).await {
        tracing::warn!(%error, key = %rollback.key, "paired membership removal did not settle");
        if rollback.previous.is_none() {
            return;
        }
    }
    if let Err(error) = rollback_admit(data, node, rollback.key, rollback.previous).await {
        tracing::warn!(%error, "paired address rollback did not settle");
    }
}

async fn rollback_admit(
    data: &Path,
    node: &Arc<defra_node::Node>,
    key: String,
    previous: Option<HomeDevice>,
) -> Result<()> {
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    device_sync::rollback(data, own, key, previous, |devices| {
        node.set_embedded_vera_devices(devices)
    })
    .await
}

/// A paired device's new home before it is recorded: its record, and the
/// device key it keeps once its node runs.
pub(crate) struct PairedHome {
    deployment: Deployment,
    device: DeviceKey,
}

/// On the joining device, whose Node is `node` and whose new home is at
/// `data`: check that the account registered `node` as the pairing says,
/// and return the home as a backup of the active device the pairing names,
/// with the account-signed registration of its Node and its transport
/// scope. Nothing is written; the caller creates the home
/// (`initialize_paired`).
pub(crate) fn paired_home(data: &Path, pairing: Pairing, node: &str) -> Result<PairedHome> {
    let own = embedded_vera::transport_key(&pairing.device);
    let listen = pairing
        .devices
        .iter()
        .find(|listed| listed.key == own && listed.part == DevicePart::Backup)
        .filter(|listed| listed.node == node)
        .map(|listed| listed.address)
        .ok_or(DocumentAcpError::PairingDamaged)?;
    pairing.verified_registration(node)?;
    if !pairing
        .devices
        .iter()
        .any(|listed| listed.part == DevicePart::Active)
    {
        return Err(DocumentAcpError::PairingDamaged);
    }
    let record = String::from_utf8(pairing.record).map_err(|_| DocumentAcpError::PairingDamaged)?;
    if recorded_deployment(data)?.is_some() {
        return Err(DocumentAcpError::DeploymentReplaced {
            path: data.join(DEPLOYMENT_RECORD),
        });
    }
    Ok(PairedHome {
        deployment: Deployment {
            consensus_key: pairing.consensus_key,
            keys: None,
            connection: VeraConnection::Shared {
                account: pairing.account,
                device: SharedDevice::Backup {
                    active: pairing.active,
                },
            },
            transport: Some(pairing.transport),
            listen: Some(listen),
            interface: (!listen.ip().is_loopback()).then_some(listen.ip()),
            dialable: None,
            devices: pairing.devices,
            membership: Some(Membership {
                record,
                registration: pairing.registration,
            }),
            joined: true,
            pending: None,
            pending_handover: None,
            pending_device_add: None,
            pending_pairing_grants: Vec::new(),
        },
        device: pairing.device,
    })
}

/// The home of a device paired with a shared home, created from what
/// the active device's `pairing` gave it: the same store, schema and
/// records as any new home, with this device following the active one.
/// The pairing's registration of `node` is checked against its account
/// before anything is kept, and the home's node starts once as a backup,
/// catching up with the active device, before the home is recorded.
pub async fn initialize_paired(
    fresh: FreshBackendStore<'_>,
    key: &StoreKey,
    node: &Arc<dyn NodeIdentity>,
    pairing: Pairing,
) -> std::result::Result<(), BackendProtectionError> {
    let did = node.did();
    if did.is_empty() {
        return Err(BackendProtectionError::InvalidProvenance);
    }
    let account = pairing.account().clone();
    if account.as_str() == did {
        return Err(BackendProtectionError::NodeOwnedNodeAcp);
    }
    let data = fresh.data_path().to_path_buf();
    let paired = super::switch::run_blocking_record(&data, {
        let did = did.to_owned();
        move |data| paired_home(data, pairing, &did)
    })
    .await?;
    let PairedHome { deployment, device } = paired;
    let keep_device = device.clone();
    let keep_key = key.duplicate();
    let hooks = crate::lifecycle();
    fresh
        .initialize_paired_with(
            key,
            node,
            PairedDeployment {
                account,
                deployment,
                device,
            },
            hooks.as_ref(),
            move |deployment, started| {
                async move {
                    let keys = embedded_vera::keep_device(keep_device, &keep_key, &vera_dir(&data))
                        .await?;
                    let mut deployment = Deployment {
                        keys: Some(keys),
                        ..deployment
                    };
                    reach::follow(
                        &mut deployment,
                        embedded_vera::bound_listen(started)?,
                        started
                            .node_identity_did()
                            .ok_or(DocumentAcpError::Unavailable)?,
                    )?;
                    Ok(deployment)
                }
                .boxed()
            },
        )
        .await
}

#[cfg(test)]
pub(super) mod tests;
