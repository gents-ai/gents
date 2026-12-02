//! The account's devices a shared home names in its record: configuration
//! the host keeps, not state of the home. Each device's node reads it when it
//! starts, so a change takes effect when the node starts again.

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{recorded_deployment, DocumentAcpError, Result, DEPLOYMENT_RECORD};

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
    /// The device's Node identity.
    pub node: String,
    /// The part the device took when it was listed.
    pub part: DevicePart,
    /// The hub an always-on device runs for the account's other devices,
    /// as `<peer id>@<udp address>`; none for a device that runs no hub.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hub: Option<String>,
}

/// Whether a listed device validates the home or follows the one that does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePart {
    Active,
    Backup,
}

/// The devices the shared home at `data` lists, this device included; none
/// for a home that is not shared.
pub fn recorded_devices(data: &Path) -> Result<Vec<HomeDevice>> {
    Ok(recorded_deployment(data)?
        .map(|deployment| deployment.devices)
        .unwrap_or_default())
}

/// List `device` in the shared home at `data`, replacing an entry with the
/// same key. The home's node uses the list from its next start.
pub fn list_device(data: &Path, device: HomeDevice) -> Result<()> {
    let path = data.join(DEPLOYMENT_RECORD);
    let mut deployment = recorded_deployment(data)?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing { path: path.clone() })?;
    if deployment.devices.is_empty() {
        return Err(DocumentAcpError::NotShared);
    }
    deployment.devices.retain(|listed| listed.key != device.key);
    deployment.devices.push(device);
    super::rewrite(data, &deployment).map_err(|source| DocumentAcpError::Inspect { path, source })
}

/// The hubs the devices of the shared home at `data` run, in list order;
/// none for a home that is not shared.
pub fn listed_hubs(data: &Path) -> Result<Vec<String>> {
    Ok(recorded_devices(data)?
        .into_iter()
        .filter_map(|device| device.hub)
        .collect())
}

/// Record `hub` as the hub this device runs in the shared home at `data`,
/// or that it runs none. This device is the listed one at the address its
/// node listens on.
pub fn list_own_hub(data: &Path, hub: Option<String>) -> Result<()> {
    let path = data.join(DEPLOYMENT_RECORD);
    let mut deployment = recorded_deployment(data)?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing { path: path.clone() })?;
    if deployment.devices.is_empty() {
        return Err(DocumentAcpError::NotShared);
    }
    let own = deployment
        .devices
        .iter_mut()
        .find(|listed| Some(listed.address) == deployment.listen)
        .ok_or(DocumentAcpError::DevicesDamaged)?;
    if own.hub == hub {
        return Ok(());
    }
    own.hub = hub;
    super::rewrite(data, &deployment).map_err(|source| DocumentAcpError::Inspect { path, source })
}

/// Put `devices` back as the list of the shared home at `data`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(super) fn replace_devices(data: &Path, devices: Vec<HomeDevice>) -> Result<()> {
    let path = data.join(DEPLOYMENT_RECORD);
    let mut deployment = recorded_deployment(data)?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing { path: path.clone() })?;
    deployment.devices = devices;
    super::rewrite(data, &deployment).map_err(|source| DocumentAcpError::Inspect { path, source })
}

#[cfg(test)]
mod tests;
