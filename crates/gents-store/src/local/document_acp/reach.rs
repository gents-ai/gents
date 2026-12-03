//! Where the account's other devices reach this device of a shared home.
//!
//! The device's node listens on a port the system picked at the home's first
//! start, on loopback or on the interface the host states. The home keeps
//! the listener its node bound and lists the device at it, or at the address
//! the host states the others dial instead, as through a forwarder. A start
//! that finds the kept port held by another program takes a new one, and the
//! home keeps and lists that from then on (`HomeReach` in the Lean model).

use std::net::{IpAddr, SocketAddr};
use std::path::Path;

use serde::{Deserialize, Serialize};

use super::{recorded_deployment, DocumentAcpError, Result, VeraConnection, DEPLOYMENT_RECORD};

/// What a device's host states, at each start, of how the account's other
/// devices reach it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StatedReach {
    /// The interface the home's node listens on for the other devices;
    /// loopback when none is stated.
    pub interface: Option<IpAddr>,
    /// The address the other devices dial this device at when it is not the
    /// listener's own, as through a forwarder.
    pub address: Option<SocketAddr>,
}

/// Keep `stated` with the shared home at `data` and list this device at
/// the address it states; the home's node listens and announces by it from
/// its next start. A home that is not shared keeps nothing.
pub fn state_reach(data: &Path, stated: StatedReach) -> Result<()> {
    let path = data.join(DEPLOYMENT_RECORD);
    let Some(mut deployment) = recorded_deployment(data)? else {
        return Ok(());
    };
    if !matches!(deployment.connection, VeraConnection::Shared { .. })
        || (deployment.interface, deployment.dialable) == (stated.interface, stated.address)
    {
        return Ok(());
    }
    let listed = deployment.listed_at();
    deployment.interface = stated.interface;
    deployment.dialable = stated.address;
    if let (Some(listed), Some(dialed)) = (listed, deployment.listed_at()) {
        for device in &mut deployment.devices {
            if device.address == listed {
                device.address = dialed;
            }
        }
    }
    super::rewrite(data, &deployment).map_err(|source| DocumentAcpError::Inspect { path, source })
}

/// `HomeReach.Port`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Port {
    Kept,
    Fresh,
}

/// `HomeReach.listenPort`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(crate) fn listen_port(kept: bool, free: bool) -> Port {
    if kept && free {
        Port::Kept
    } else {
        Port::Fresh
    }
}

/// The listener a start asks for: on `interface`, or loopback without one,
/// at the port of the listener the home `kept` while nothing else holds it,
/// and otherwise at a port the system picks.
#[cfg(feature = "vera")]
pub(super) fn listener(kept: Option<SocketAddr>, interface: Option<IpAddr>) -> SocketAddr {
    let host = interface.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST));
    let free = kept.is_some_and(|kept| {
        std::net::TcpListener::bind(SocketAddr::new(host, kept.port())).is_ok()
    });
    match (listen_port(kept.is_some(), free), kept) {
        (Port::Kept, Some(kept)) => SocketAddr::new(host, kept.port()),
        _ => SocketAddr::new(host, 0),
    }
}

/// `HomeReach.follow`: keep in `deployment` the listener its node `bound`
/// and list the device whose Node is `node` at the address the others dial.
/// Says whether `deployment` changed.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(super) fn follow(
    deployment: &mut super::Deployment,
    bound: SocketAddr,
    node: &str,
) -> Result<bool> {
    let listed = deployment.dialable.unwrap_or(bound);
    let relisted = super::devices::relist(&mut deployment.devices, node, listed)?;
    let rebound = deployment.listen != Some(bound);
    deployment.listen = Some(bound);
    Ok(relisted || rebound)
}

/// Once the node of the shared home at `data` runs: keep the listener it
/// bound and list this device where the others dial it, when the home's
/// record says otherwise.
#[cfg(feature = "vera")]
pub(crate) async fn keep_bound(data: &Path, node: &defra_node::Node) -> Result<()> {
    let Some(mut deployment) = recorded_deployment(data)? else {
        return Ok(());
    };
    if !matches!(deployment.connection, VeraConnection::Shared { .. }) {
        return Ok(());
    }
    let bound = super::embedded_vera::bound_listen(node)?;
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    if !follow(&mut deployment, bound, own)? {
        return Ok(());
    }
    let path = data.join(DEPLOYMENT_RECORD);
    let data = data.to_path_buf();
    tokio::task::spawn_blocking(move || super::rewrite(&data, &deployment))
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path: path.clone(),
            source: std::io::Error::other(source),
        })?
        .map_err(|source| DocumentAcpError::Inspect { path, source })
}

/// `HomeReach.Host`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Host {
    Loopback,
    Unspecified,
    Other,
}

/// `HomeReach.Reach`: who can dial an address, by its form alone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reach {
    /// Only programs on this machine.
    ThisMachine,
    /// Nobody: the address names no host.
    Nobody,
    /// Other machines, where the network carries them there.
    OtherMachines,
}

/// `HomeReach.reach`.
pub(crate) fn reach(host: Host) -> Reach {
    match host {
        Host::Loopback => Reach::ThisMachine,
        Host::Unspecified => Reach::Nobody,
        Host::Other => Reach::OtherMachines,
    }
}

fn host(address: SocketAddr) -> Host {
    let ip = address.ip().to_canonical();
    if ip.is_loopback() {
        Host::Loopback
    } else if ip.is_unspecified() {
        Host::Unspecified
    } else {
        Host::Other
    }
}

/// Where a shared home's device listens and is listed, for a status to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct HomeReach {
    /// The listener the home's node bound at its last start.
    pub listen: SocketAddr,
    /// The address the home lists this device at for the account's other
    /// devices.
    pub listed: SocketAddr,
    /// Who can dial the listed address.
    pub reach: Reach,
}

/// Where the device of the shared home at `data` listens and is listed;
/// none for a home that is not shared.
pub fn home_reach(data: &Path) -> Result<Option<HomeReach>> {
    Ok(recorded_deployment(data)?.and_then(|deployment| {
        let listen = deployment.listen?;
        let listed = deployment.listed_at()?;
        Some(HomeReach {
            listen,
            listed,
            reach: reach(host(listed)),
        })
    }))
}

#[cfg(test)]
mod tests;
