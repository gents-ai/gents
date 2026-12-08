//! The account's devices a shared home names in its record: configuration
//! the host keeps, not state of the home. Which devices count is the list
//! the deployment's finalized state holds (`device_state`); the record is
//! the address book the node dials them at and the devices it admits before
//! the state lists them. Each device's node is configured with it when it
//! starts, and a device paired while the node runs is handed to the running
//! node.

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{recorded_deployment, update_deployment, DocumentAcpError, Result};

/// One device of a shared home.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HomeDevice {
    /// The device's transport key, the 32-byte Ed25519 public key in
    /// lowercase hexadecimal. The other devices and term certificates name
    /// the device by it.
    pub key: String,
    /// Where the device's consensus listener is reached while it validates
    /// the home.
    pub address: SocketAddr,
    /// Peer address from enrollment, used only to dial the signed device channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_address: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer_address_written: Option<u64>,
    /// The device's Node identity.
    pub node: String,
    /// The Node object registered by the account for this device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub node_document: Option<String>,
    /// The part the device took when it was listed.
    pub part: DevicePart,
    /// The hub an always-on device runs for the account's other devices,
    /// as `<peer id>@<udp address>`; none for a device that runs no hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<String>,
    /// Transport keys earlier pairings gave this device, which the account
    /// removes from the deployment's state once this one is listed
    /// (`DeviceList.removesEarlier`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub replaced: Vec<String>,
}

/// Whether a listed device validates the home or follows the one that does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePart {
    Active,
    Backup,
}

/// The devices a shared home runs with, this device included: every start
/// configures the home's node with them and the running node is kept on them
/// (`device_sync`). It is the home's own address book; whatever else names a
/// home's devices reads and changes it here, and asks the state which of
/// them count (`device_state::home_devices`).
pub(crate) struct DeviceList<'a> {
    data: &'a Path,
}

impl<'a> DeviceList<'a> {
    pub(crate) fn of(data: &'a Path) -> Self {
        Self { data }
    }

    /// The listed devices; none for a home that is not shared or that runs
    /// on an external cluster.
    pub(crate) fn read(&self) -> Result<Vec<HomeDevice>> {
        Ok(recorded_deployment(self.data)?
            .map(|deployment| deployment.devices)
            .unwrap_or_default())
    }

    /// Apply `change` to the list of a shared home and keep the result,
    /// whole or not at all. `change` returns `Some(output)` when it changed
    /// the list.
    fn change_with<T>(
        &self,
        change: impl FnOnce(&mut Vec<HomeDevice>) -> Result<Option<T>>,
    ) -> Result<Option<T>> {
        update_deployment(self.data, |deployment| {
            if deployment.connection.is_external() {
                return Err(DocumentAcpError::OnExternalCluster);
            }
            if deployment.devices.is_empty() {
                return Err(DocumentAcpError::NotShared);
            }
            change(&mut deployment.devices)
        })
    }

    /// List `device`, in place of an entry with its key or of its Node, and
    /// return any entry that was replaced.
    pub(crate) fn replace(&self, device: HomeDevice) -> Result<Option<HomeDevice>> {
        Ok(self
            .change_with(|devices| {
                let mut replaced = None;
                let mut index = 0;
                while index < devices.len() {
                    if devices[index].key == device.key || devices[index].node == device.node {
                        let removed = devices.remove(index);
                        if replaced.is_none() {
                            replaced = Some(removed);
                        }
                    } else {
                        index += 1;
                    }
                }
                devices.push(device);
                Ok(Some(replaced))
            })?
            .flatten())
    }

    /// List `device`, in place of an entry with its key or of its Node.
    pub(crate) fn list(&self, device: HomeDevice) -> Result<()> {
        let _ = self.replace(device)?;
        Ok(())
    }

    #[cfg(feature = "vera")]
    pub(super) fn remember_peer_address(&self, node: &str, address: String) -> Result<()> {
        let _ = self.change_with(|devices| {
            let device = devices
                .iter_mut()
                .find(|device| device.node == node)
                .ok_or(DocumentAcpError::DevicesDamaged)?;
            if device.peer_address.as_deref() == Some(address.as_str()) {
                return Ok(None);
            }
            device.peer_address = Some(address);
            Ok(Some(()))
        })?;
        Ok(())
    }

    #[cfg(feature = "vera")]
    pub(super) fn refresh_peer_address(
        &self,
        key: &str,
        listed: bool,
        address: String,
        vera_address: Option<std::net::SocketAddr>,
        written: u64,
        matches_enrolled_peer: impl FnOnce(&str) -> bool,
    ) -> Result<()> {
        let _ = self.change_with(|devices| {
            if let Some(device) = devices.iter_mut().find(|device| device.key == key) {
                let bound = device
                    .peer_address
                    .as_deref()
                    .is_some_and(matches_enrolled_peer);
                if !accepts_peer_address(listed, bound, written, device.peer_address_written) {
                    return Err(DocumentAcpError::DeviceAddressRefused);
                }
                device.peer_address = Some(address);
                device.peer_address_written = Some(written);
                if let Some(vera_address) = vera_address {
                    device.address = vera_address;
                }
                return Ok(Some(()));
            }
            let Some(vera_address) = vera_address.filter(|_| listed) else {
                return Err(DocumentAcpError::DeviceAddressRefused);
            };
            devices.push(HomeDevice {
                key: key.to_owned(),
                address: vera_address,
                peer_address: Some(address),
                peer_address_written: Some(written),
                node: String::new(),
                node_document: None,
                part: super::DevicePart::Backup,
                hub: None,
                replaced: Vec::new(),
            });
            Ok(Some(()))
        })?;
        Ok(())
    }

    /// Take the device with transport key `key` off the list and re-list
    /// `previous` if one was replaced.
    #[cfg_attr(not(feature = "vera"), allow(dead_code))]
    pub(crate) fn restore(&self, key: &str, previous: Option<HomeDevice>) -> Result<()> {
        let _ = self.change_with(|devices| {
            let before = devices.clone();
            devices.retain(|device| device.key != key);
            if let Some(previous) = previous {
                if !devices
                    .iter()
                    .any(|listed| listed.key == previous.key || listed.node == previous.node)
                {
                    devices.push(previous);
                }
            }
            Ok((*devices != before).then_some(()))
        })?;
        Ok(())
    }
}

/// An address a device holds of another device of the home, with the time
/// that device wrote it, as one device relays it to another.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RelayedAddress {
    /// The transport key of the device the address reaches.
    pub key: String,
    /// The device's peer address, as its own refresh named it.
    pub address: String,
    /// Where the device's consensus listener is reached.
    pub vera_address: SocketAddr,
    /// When the device wrote the refresh that named the address.
    pub written: u64,
}

#[cfg(feature = "vera")]
impl DeviceList<'_> {
    /// The addresses the list holds of devices other than `asker` and the one
    /// whose Node is `own_node`, each with the time its device wrote it.
    pub(super) fn relayable(&self, asker: &str, own_node: &str) -> Result<Vec<RelayedAddress>> {
        Ok(self
            .read()?
            .into_iter()
            .filter(|device| device.key != asker && device.node != own_node)
            .filter_map(|device| {
                Some(RelayedAddress {
                    written: device.peer_address_written?,
                    address: device.peer_address?,
                    key: device.key,
                    vera_address: device.address,
                })
            })
            .collect())
    }

    /// Keep each of `relayed` that `DeviceList.acceptsRelayedAddress`
    /// accepts: for a key `listed` says the state lists, not this device's
    /// own (`own_node`), naming the transport peer `same_peer` finds in the
    /// address held, and written later than the address held. Says whether
    /// the list changed.
    pub(super) fn take_relayed(
        &self,
        own_node: &str,
        relayed: &[RelayedAddress],
        listed: impl Fn(&str) -> bool,
        same_peer: impl Fn(&str, &str) -> bool,
    ) -> Result<bool> {
        Ok(self
            .change_with(|devices| {
                let mut changed = false;
                for entry in relayed {
                    let held = devices.iter().position(|device| device.key == entry.key);
                    let (peer, previous) = held.map_or((true, None), |index| {
                        let device = &devices[index];
                        (
                            device
                                .peer_address
                                .as_deref()
                                .is_none_or(|held| same_peer(held, &entry.address)),
                            device.peer_address_written,
                        )
                    });
                    let own = held.is_some_and(|index| devices[index].node == own_node);
                    let newer = previous.is_none_or(|previous| previous < entry.written);
                    if own || !accepts_relayed_address(listed(&entry.key), peer, newer) {
                        continue;
                    }
                    match held {
                        Some(index) => {
                            let device = &mut devices[index];
                            device.peer_address = Some(entry.address.clone());
                            device.peer_address_written = Some(entry.written);
                            device.address = entry.vera_address;
                        }
                        None => devices.push(HomeDevice {
                            key: entry.key.clone(),
                            address: entry.vera_address,
                            peer_address: Some(entry.address.clone()),
                            peer_address_written: Some(entry.written),
                            node: String::new(),
                            node_document: None,
                            part: DevicePart::Backup,
                            hub: None,
                            replaced: Vec::new(),
                        }),
                    }
                    changed = true;
                }
                Ok(changed.then_some(()))
            })?
            .is_some())
    }
}

/// `DeviceList.acceptsRelayedAddress`.
#[cfg(feature = "vera")]
fn accepts_relayed_address(listed: bool, same_peer: bool, newer: bool) -> bool {
    listed && same_peer && newer
}

#[cfg(feature = "vera")]
fn accepts_peer_address(listed: bool, bound: bool, written: u64, previous: Option<u64>) -> bool {
    listed && bound && previous.is_none_or(|previous| previous < written)
}

/// `DeviceList.maxSharedDevices`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(crate) const MAX_SHARED_HOME_DEVICES: usize = 3;

/// `DeviceList.canAdmitDevice`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(crate) fn can_admit_device(current_count: usize, already_listed: bool) -> bool {
    already_listed || current_count < MAX_SHARED_HOME_DEVICES
}

/// The devices the shared home at `data` lists, this device included; none
/// for a home that is not shared.
pub fn recorded_devices(data: &Path) -> Result<Vec<HomeDevice>> {
    DeviceList::of(data).read()
}

/// List `device` in the shared home at `data`, replacing an entry with the
/// same key or of the same Node. The home's node uses the list from its
/// next start.
pub fn list_device(data: &Path, device: HomeDevice) -> Result<()> {
    DeviceList::of(data).list(device)
}

/// The hubs the devices of the shared home at `data` run, in list order;
/// none for a home that is not shared.
pub fn listed_hubs(data: &Path) -> Result<Vec<String>> {
    Ok(recorded_devices(data)?
        .into_iter()
        .filter_map(|device| device.hub)
        .collect())
}

/// Record `hub` as the hub the device with Node DID `own_node` runs in the
/// shared home at `data`, or that it runs none.
pub fn list_own_hub(data: &Path, own_node: &str, hub: Option<String>) -> Result<()> {
    update_deployment(data, |deployment| {
        if deployment.connection.is_external() {
            return Err(DocumentAcpError::OnExternalCluster);
        }
        if deployment.devices.is_empty() {
            return Err(DocumentAcpError::NotShared);
        }
        let mut matches = deployment
            .devices
            .iter_mut()
            .filter(|listed| listed.node == own_node);
        let (Some(own), None) = (matches.next(), matches.next()) else {
            return Err(DocumentAcpError::DevicesDamaged);
        };
        if own.hub == hub {
            return Ok(None);
        }
        own.hub = hub;
        Ok(Some(()))
    })?;
    Ok(())
}

/// List the device whose Node is `node` at `address`, and say whether the
/// list changed. A list that names `node` other than once is damaged.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(super) fn relist(devices: &mut [HomeDevice], node: &str, address: SocketAddr) -> Result<bool> {
    let mut own = devices.iter_mut().filter(|listed| listed.node == node);
    let (Some(listed), None) = (own.next(), own.next()) else {
        return Err(DocumentAcpError::DevicesDamaged);
    };
    if listed.address == address {
        return Ok(false);
    }
    listed.address = address;
    Ok(true)
}

#[cfg(test)]
mod tests;
