//! Pairing a device with a shared home: the active device gives the joining
//! device its device key, the deployment's export, the home's device list and
//! where to reach the active device, and the joining device creates its home
//! from them (`FreshBackendStore::initialize_paired`, from [`paired_home`])
//! and starts as a backup.
//!
//! The joining device's key is generated on the active device, so it exists
//! on both devices until the pairing ends; the active device keeps no copy:
//! it lists only the key's public half, and the private half leaves with the
//! [`Pairing`] and is erased when that is dropped.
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
//! Limits of this step:
//! - The active device's node reports no address it bound, so the dial
//!   address comes from configuration ([`pair_device`]'s `dial`). A shared
//!   home listens on loopback, so a backup on another machine cannot reach
//!   it yet. The joining device states where it listens in its signed
//!   request.
//! - The node admits devices it was started with, so admitting the joining
//!   device restarts the active device's node ([`admit_listed_devices`]).
//! - A backup's first start imports the home's whole history before it
//!   returns.

use std::future::Future;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use gents_protocol::enrollment::{decode_listen_address, EnrollmentRequestRecord};
use vera_embedded::{DeviceKey, SoloDeployment};

use super::embedded_vera;
use super::{
    recorded_deployment, vera_dir, Deployment, DevicePart, DocumentAcpError, HomeDevice, Result,
    SharedDevice, VeraConnection, DEPLOYMENT_RECORD,
};
use crate::config_client::ConfigAccess;
use crate::local::store_key::StoreKey;
use crate::schema::catalog::SharedTransportHome;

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
/// device needs to follow the home and, later, to take it over. It holds the
/// device's private key and the home's signing material, which are erased
/// when it is dropped.
pub struct Pairing {
    account: identity::Did,
    consensus_key: String,
    device: DeviceKey,
    deployment: SoloDeployment,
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
        let registered = crate::config_client::verified_publisher_node(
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

/// On the active device of the shared home at `data`, whose node is `node`:
/// generate a device key for the candidate of `request`, list it as a
/// backup at the address the request names, admit it by handing `node` to
/// `restart`, and return what the joining device needs, with what `restart`
/// returned. The joining device dials the active device at `dial`.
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
/// `restart` must shut `node` down, drop it, and start the home's node again
/// from its record, as the host starts it; until the node runs again the
/// home takes no writes. If `restart` fails, the device is taken off the
/// list again; its Node registration and group membership stay, and pairing
/// the device again reuses them.
pub async fn pair_device<T, E, F, Fut>(
    data: &Path,
    node: Arc<defra_node::Node>,
    owner: &ConfigAccess,
    request: &EnrollmentRequestRecord,
    dial: SocketAddr,
    restart: F,
) -> Result<(Pairing, T)>
where
    F: FnOnce(Arc<defra_node::Node>) -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let joining = JoiningDevice::from_request(request)?;
    let record = recorded_deployment(data)?.ok_or_else(|| DocumentAcpError::DeploymentMissing {
        path: data.join(DEPLOYMENT_RECORD),
    })?;
    let account = match &record.connection {
        VeraConnection::Shared {
            account,
            device: SharedDevice::Active,
        } if !record.devices.is_empty() => account.clone(),
        VeraConnection::Shared { .. } => return Err(DocumentAcpError::NotActive),
        VeraConnection::Solo
        | VeraConnection::ExternalHost { .. }
        | VeraConnection::ExternalFollower { .. } => return Err(DocumentAcpError::NotShared),
    };
    let scope = record
        .transport
        .clone()
        .filter(|scope| scope.account == account)
        .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    if !owner.signs_as_account(&account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let candidate =
        identity::Did::new(&joining.node).map_err(|_| DocumentAcpError::PairingMismatch)?;
    let device_node = owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let registration = owner
        .device_registration_evidence(&candidate, &device_node)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let transport = SharedTransportHome {
        account: account.clone(),
        group: scope.group,
        host_node: scope.host_node,
        device_node,
    };
    let deployment = node
        .embedded_vera()
        .ok_or(DocumentAcpError::Unavailable)?
        .export()
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    let device = embedded_vera::new_device()?;
    super::list_device(
        data,
        HomeDevice {
            key: embedded_vera::transport_key(&device),
            address: joining.listen,
            node: joining.node,
            part: DevicePart::Backup,
            hub: None,
        },
    )?;
    let restarted = match admit_listed_devices(node, restart).await {
        Ok(restarted) => restarted,
        Err(error) => {
            super::devices::replace_devices(data, record.devices)?;
            return Err(error);
        }
    };
    Ok((
        Pairing {
            account,
            consensus_key: record.consensus_key,
            device,
            deployment,
            devices: super::recorded_devices(data)?,
            active: dial,
            registration,
            transport,
        },
        restarted,
    ))
}

/// Make the active device's node admit the devices its home lists. The
/// pinned node reads the list only when it starts, so this restarts it; a
/// node that takes a new list while it runs replaces the restart here.
async fn admit_listed_devices<T, E, F, Fut>(node: Arc<defra_node::Node>, restart: F) -> Result<T>
where
    F: FnOnce(Arc<defra_node::Node>) -> Fut,
    Fut: Future<Output = std::result::Result<T, E>>,
    E: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    restart(node)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(source.into()))
}

/// A paired device's new home before it is recorded: its record, and the
/// device key and signing material it keeps once its node runs.
pub(crate) struct PairedHome {
    deployment: Deployment,
    device: DeviceKey,
    takeover: SoloDeployment,
}

impl PairedHome {
    /// The record the home will have.
    pub(crate) fn deployment(&self) -> &Deployment {
        &self.deployment
    }

    /// The device key the home's node follows the active device under.
    pub(crate) fn device(&self) -> DeviceKey {
        self.device.clone()
    }

    /// Keep the device key and the deployment's export where the home at
    /// `data` keeps its store key `key`, and return the home's record.
    pub(crate) async fn keep(self, data: &Path, key: &StoreKey) -> Result<Deployment> {
        let keys =
            embedded_vera::keep_paired(self.device, self.takeover, key, &vera_dir(data)).await?;
        Ok(Deployment {
            keys: Some(keys),
            ..self.deployment
        })
    }
}

/// On the joining device, whose Node is `node` and whose new home is at
/// `data`: check that the account registered `node` as the pairing says,
/// and return the home as a backup of the active device the pairing names,
/// with the account-signed registration of its Node and its transport
/// scope. Nothing is written; the caller creates the home
/// (`FreshBackendStore::initialize_paired`).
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
    let record = String::from_utf8(pairing.deployment.record().to_vec())
        .map_err(|_| DocumentAcpError::PairingDamaged)?;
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
                    record,
                    active: pairing.active,
                    registration: pairing.registration,
                },
            },
            transport: Some(pairing.transport),
            listen: Some(listen),
            dialable: None,
            devices: pairing.devices,
        },
        device: pairing.device,
        takeover: pairing.deployment,
    })
}

#[cfg(test)]
mod tests;
