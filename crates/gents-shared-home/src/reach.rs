//! Where the account's other devices reach this device of a shared home.
//!
//! The device's node listens on a port the system picked at the home's first
//! start, or the one a joining device's request named, on loopback or on the interface the host states. The home keeps
//! the listener its node bound and lists the device at it, or at the address
//! the host states the others dial instead, as through a forwarder. A start
//! that finds the kept port held by another program waits for it when the
//! home is the active device of one that lists a backup, and ends with the
//! port named once the wait is over; any other home asks for the kept port
//! without looking first, and when its node is refused it starts once more
//! on a new port, which it keeps and lists from then on (`HomeReach` in the
//! Lean model). So does the home a joining device creates, whose request named its
//! port long before its node binds it. A home on an external cluster runs no node, so it keeps and
//! lists no listener.

use std::net::{IpAddr, SocketAddr};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};

#[cfg(feature = "vera")]
use gents_store::local::document_acp::ListenAsk;
#[cfg(feature = "vera")]
use gents_store::local::document_acp::{
    embedded_vera, vera_dir, DocumentAcpError, DEPLOYMENT_RECORD,
};
use gents_store::local::document_acp::{
    recorded_deployment, update_deployment_if_present, Deployment, SharedDevice, VeraConnection,
};

use crate::Result;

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

/// Keep `stated` with the shared home at `data` and list the device with Node
/// DID `own_node` at the address it states; the home's node listens and
/// announces by it from its next start. A home that is not shared keeps
/// nothing.
pub fn state_reach(data: &Path, own_node: &str, stated: StatedReach) -> Result<()> {
    update_deployment_if_present(data, |deployment| {
        if !runs_shared_node(&deployment.connection)
            || (deployment.interface, deployment.dialable) == (stated.interface, stated.address)
        {
            return Ok(None);
        }
        deployment.interface = stated.interface;
        deployment.dialable = stated.address;
        if let Some(dialed) = deployment.listed_at() {
            let _ = super::devices::relist(&mut deployment.devices, own_node, dialed)?;
        }
        Ok(Some(()))
    })?;
    Ok(())
}

/// Whether the home is shared and this device runs its node, which has a
/// listener: a home on an external cluster runs none.
fn runs_shared_node(connection: &VeraConnection) -> bool {
    match connection {
        VeraConnection::Shared { device, .. } => !device.is_external(),
        VeraConnection::Solo { .. } | VeraConnection::Client { .. } => false,
    }
}

/// `HomeReach.Port`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Port {
    Kept,
    Fresh,
    Awaited,
}

/// `HomeReach.listenPort`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(crate) fn listen_port(kept: bool, free: bool, dialed: bool) -> Port {
    match (kept, free, dialed) {
        (false, _, _) | (true, false, false) => Port::Fresh,
        (true, true, _) => Port::Kept,
        (true, false, true) => Port::Awaited,
    }
}

/// `HomeReach.restartsFresh`.
pub(crate) fn restarts_fresh(asked: Port, dialed: bool) -> bool {
    asked == Port::Kept && !dialed
}

/// After a start of the home `deployment` describes, for the device whose
/// Node is `own`, was refused the listener it asked for: whether its node
/// starts once more on a port the system picks. A home that kept no port asked
/// for one the system picks.
pub(crate) fn restarts_fresh_after_refusal(deployment: &Deployment, own: &str) -> bool {
    let asked = match deployment.listen {
        Some(_) => Port::Kept,
        None => Port::Fresh,
    };
    runs_shared_node(&deployment.connection) && restarts_fresh(asked, dialed(deployment, own))
}

/// `HomeReach.waitDelayMs`.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(crate) fn wait_delay(attempt: u32) -> Option<Duration> {
    const BASE: Duration = Duration::from_millis(250);
    const REPEATS: u32 = 4;
    (attempt < REPEATS).then(|| BASE * 2u32.pow(attempt))
}

/// Whether the account's other devices dial the device whose Node is `own`
/// at the address `deployment` lists it at: it is the active device of a
/// home that lists another.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(super) fn dialed(deployment: &Deployment, own: &str) -> bool {
    matches!(
        deployment.connection,
        VeraConnection::Shared {
            device: SharedDevice::Active,
            ..
        }
    ) && deployment.devices.iter().any(|device| device.node != own)
}

#[cfg(feature = "vera")]
fn host(interface: Option<IpAddr>) -> IpAddr {
    interface.unwrap_or(IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
}

#[cfg(feature = "vera")]
fn free(host: IpAddr, port: u16) -> bool {
    std::net::TcpListener::bind(SocketAddr::new(host, port)).is_ok()
}

/// The listener a start asks for: on `interface`, or loopback without one,
/// at the port of the listener the home `kept`, and at a port the system
/// picks for a home that kept none or whose earlier start was refused the
/// kept one (`ListenAsk::Fresh`). A dialed home has waited for its port
/// before ([`await_port`]); any other asks without looking, since a look
/// leaves the port free for another program to take before the node binds.
#[cfg(feature = "vera")]
pub(super) fn listener(
    kept: Option<SocketAddr>,
    interface: Option<IpAddr>,
    ask: ListenAsk,
) -> SocketAddr {
    let host = host(interface);
    match (ask, kept) {
        (ListenAsk::Kept, Some(kept)) => SocketAddr::new(host, kept.port()),
        _ => SocketAddr::new(host, 0),
    }
}

/// Before the node of the home at `data` starts for the device whose Node is
/// `own`: wait for the port the home keeps while another program holds it
/// and the account's other devices dial it (`Port::Awaited`). Once the wait
/// is over the open ends with the port named, the home's record unchanged,
/// and the next open waits again.
#[cfg(feature = "vera")]
pub(crate) async fn await_port(data: &Path, own: &str) -> Result<()> {
    let Some(deployment) = super::switch::run_blocking_record(data, recorded_deployment).await?
    else {
        return Ok(());
    };
    let Some(kept) = deployment.listen else {
        return Ok(());
    };
    let (host, dialed) = (host(deployment.interface), dialed(&deployment, own));
    if !dialed {
        return Ok(());
    }
    let mut attempt = 0;
    while listen_port(true, free(host, kept.port()), dialed) == Port::Awaited {
        let Some(delay) = wait_delay(attempt) else {
            return Err(DocumentAcpError::PortHeld { port: kept.port() });
        };
        nuclei::time::sleep(delay).await;
        attempt += 1;
    }
    Ok(())
}

/// `HomeReach.follow`: keep in `deployment` the listener its node `bound`
/// and list the device whose Node is `node` at the address the others dial.
/// Says whether `deployment` changed.
#[cfg_attr(not(feature = "vera"), allow(dead_code))]
pub(super) fn follow(deployment: &mut Deployment, bound: SocketAddr, node: &str) -> Result<bool> {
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
    let bound = embedded_vera::bound_listen(node).ok();
    let own = node.node_identity_did().map(str::to_owned);
    let path = data.join(DEPLOYMENT_RECORD);
    let data = data.to_path_buf();
    nuclei::task::spawn_blocking(move || {
        update_deployment_if_present(&data, |deployment| {
            if !runs_shared_node(&deployment.connection) {
                return Ok(None);
            }
            let bound = bound.ok_or(DocumentAcpError::Unavailable)?;
            let own = own.as_deref().ok_or(DocumentAcpError::Unavailable)?;
            Ok(follow(deployment, bound, own)?.then_some(()))
        })
    })
    .join()
    .await
    .map_err(|source| DocumentAcpError::Inspect {
        path,
        source: std::io::Error::other(source.to_string()),
    })??;
    Ok(())
}

/// Where this device, a backup of the shared home at `data` whose node is
/// `node`, reaches the home's active device: the address the active device
/// last announced to the running node, or else the one the home's record
/// names. A start dials the address the node recorded
/// ([`keep_moved_active`]), which the active device announces again shortly
/// after it connects. None for a device that is not a backup.
#[cfg(feature = "vera")]
pub async fn active_reach(data: &Path, node: &defra_node::Node) -> Result<Option<SocketAddr>> {
    let Some(deployment) = super::switch::run_blocking_record(data, recorded_deployment).await?
    else {
        return Ok(None);
    };
    let VeraConnection::Shared {
        device: SharedDevice::Backup { active, .. },
        ..
    } = deployment.connection
    else {
        return Ok(None);
    };
    let announced = match node.embedded_vera() {
        Some(hosted) => {
            hosted
                .active_address()
                .await
                .map_err(|source| DocumentAcpError::Inspect {
                    path: vera_dir(data),
                    source: std::io::Error::other(source),
                })?
        }
        None => None,
    };
    Ok(Some(announced.unwrap_or(active)))
}

/// How long a watch of where the active device moved holds its home's node
/// at a time: a node dropped without a shutdown is released at most this
/// long after its last other holder lets go of it.
#[cfg(feature = "vera")]
const WATCH_SLICE: std::time::Duration = std::time::Duration::from_secs(1);

/// On a backup of a shared home, for as long as `node` runs: keep the
/// address the active device announces in place of the one this device
/// dials, which the node records before it reports it, so every later start
/// dials it (`HostedNode::active_moved`). The home's own record keeps the
/// address it was paired with, which the node's record is kept for.
#[cfg(feature = "vera")]
pub(crate) fn keep_moved_active(
    node: &std::sync::Arc<defra_node::Node>,
    kept: impl Fn(SocketAddr) + Send + 'static,
) {
    if node.embedded_vera().is_none() {
        return;
    }
    let cleanup = gents_store::drop_cleanup::DropCleanup::for_node(node);
    let node = std::sync::Arc::downgrade(node);
    cleanup.spawn_unsendable(move || watch_moved_active(node, kept));
}

/// Watch `node` until it is shut down or dropped, holding it one
/// [`WATCH_SLICE`] at a time.
#[cfg(feature = "vera")]
async fn watch_moved_active(node: std::sync::Weak<defra_node::Node>, kept: impl Fn(SocketAddr)) {
    loop {
        let Some(node) = node.upgrade() else {
            return;
        };
        let Some(hosted) = node.embedded_vera().filter(|_| !node.is_shutdown()) else {
            return;
        };
        let moved = nuclei::select! {
            moved = hosted.active_moved() => moved,
            () = nuclei::time::sleep(WATCH_SLICE) => continue,
        };
        match moved {
            None => return,
            Some(Ok(address)) => {
                kept(address);
                tracing::info!(%address, "the home's active device moved; this device dials it there");
            }
            Some(Err(error)) => {
                tracing::warn!(%error, "where the home's active device moved was not kept; the next start dials the address it dialed before");
                return;
            }
        }
    }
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

fn host_of(address: SocketAddr) -> Host {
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
            reach: reach(host_of(listed)),
        })
    }))
}

#[cfg(test)]
mod tests;
