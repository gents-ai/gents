//! The hub an always-on device runs for its account's other devices, and
//! which hubs a node names.
//!
//! Directly connected devices can exchange document keys without a hub.
//! Devices that cannot reach each other directly meet through a hub.
//! An always-on device runs one in process with
//! the relay role, and a shared home's device list names it, so the
//! account's other devices use it without configuration. A hub named on the
//! command line replaces the listed ones.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use defra_node::defra_pinc::{load_or_generate_seeds, PeerSeeds, PincAllowlistConfig};
use defra_node::{spawn_pinc_hub, PincHubConfig};

/// The most hubs a node names.
pub const MAX_HUBS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum DeviceHubError {
    #[error("this device could not start relaying for the account's other devices")]
    Runtime(#[source] edge::EdgeError),
    #[error("this device could not start relaying for the account's other devices")]
    Start(#[source] defra_node::defra_pinc::Error),
    #[error(
        "{} is an older 32-byte peer key file which this version cannot load; nothing in it was changed",
        .0.display()
    )]
    LegacyPeerKey(PathBuf),
    #[error("this device could not read its peer key file")]
    InspectKey(#[source] std::io::Error),
}

/// A hub this device runs. It stops when [`stop`](Self::stop) is called or
/// when dropped.
pub struct DeviceHub {
    ticket: String,
    scope: edge::Scope,
    task: Option<edge::Task<()>>,
    edge: edge::Edge,
    key_file: PathBuf,
    bind: SocketAddr,
    members: Vec<String>,
}

impl DeviceHub {
    /// The hub as nodes name it: `<peer id>@<udp address>`.
    pub fn ticket(&self) -> &str {
        &self.ticket
    }

    /// Whether the hub's background task is still running.
    pub fn is_running(&self) -> bool {
        self.task.as_ref().is_some_and(|task| !task.is_finished())
    }

    /// Close this hub's edge scope and wait for `spawn_pinc_hub`'s background
    /// task to close its endpoint and exit.
    pub async fn stop(mut self) {
        self.close().await;
    }

    async fn close(&mut self) {
        self.scope.close();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
    }

    /// Restart the relay on the same address under the same key, closing old
    /// member sessions before any new admission takes effect. A failed bind
    /// leaves the relay closed until the reconciler can start it again.
    pub async fn refresh(
        &mut self,
        members: impl IntoIterator<Item = String>,
    ) -> Result<(), DeviceHubError> {
        let mut members: Vec<_> = members.into_iter().collect();
        members.sort_unstable();
        members.dedup();
        if self.members == members && self.is_running() {
            return Ok(());
        }
        self.close().await;
        *self = run_device_hub(&self.edge, &self.key_file, self.bind, members).await?;
        Ok(())
    }

    #[cfg(feature = "vera")]
    pub fn watch_membership(
        mut self,
        node: std::sync::Arc<defra_node::Node>,
        own_member: Option<String>,
    ) -> (nuclei::sync::oneshot::Sender<()>, edge::Task<()>) {
        let (stop, mut shutdown) = nuclei::sync::oneshot::channel();
        let edge = self.edge.clone();
        let task = edge.spawn_pinned(move || async move {
            let desk = gents_store::node_extension::attached::<crate::HomeDesk>(&node);
            let mut interval = nuclei::time::interval(std::time::Duration::from_secs(2));
            interval.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
            let mut events = node.subscribe(&[defra_node::EventName::AcpHeightAdvanced]);
            let mut consecutive_failures = 0_u64;
            loop {
                if node.is_shutdown() { break; }
                nuclei::select! {
                    _ = &mut shutdown => break,
                    _ = interval.tick() => {},
                    event = events.recv() => if event.is_none() { break; },
                }
                let mut members: Vec<_> = own_member.iter().cloned().collect();
                if let Some(desk) = &desk {
                    match desk.listed_peers_with_addresses().await {
                        Ok(devices) => members.extend(devices.into_iter().filter_map(|device| {
                            let address = device.peer_address?;
                            defra_node::defra_pinc::parse_public_peer_addr(&address).ok().map(|(peer, _)| peer.as_str().to_owned())
                        })),
                        Err(error) => {
                            consecutive_failures = consecutive_failures.saturating_add(1);
                            if consecutive_failures.is_power_of_two() {
                                tracing::warn!(%error, consecutive_failures, "the home could not verify relay membership");
                            }
                            self.close().await;
                            continue;
                        }
                    }
                }
                consecutive_failures = 0;
                if let Err(error) = self.refresh(members).await {
                    tracing::warn!(%error, "the shared-home relay did not restart with its current membership");
                }
            }
            self.stop().await;
        }).within(std::time::Duration::MAX);
        (stop, task)
    }
}

impl Drop for DeviceHub {
    fn drop(&mut self) {
        self.scope.close();
    }
}

impl std::fmt::Debug for DeviceHub {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("DeviceHub")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

async fn load_peer_seeds(edge: &edge::Edge, key_file: &Path) -> Result<PeerSeeds, DeviceHubError> {
    let check_path = key_file.to_path_buf();
    let legacy = edge
        .spawn_blocking(move || gents_store::local::home::is_legacy_peer_key_file(&check_path))
        .await
        .map_err(DeviceHubError::Runtime)?
        .map_err(DeviceHubError::InspectKey)?;
    if legacy {
        return Err(DeviceHubError::LegacyPeerKey(key_file.to_path_buf()));
    }
    load_or_generate_seeds(edge, Some(key_file))
        .await
        .map_err(DeviceHubError::Start)
}

/// Read or create a file-backed PINC identity and return its public peer ID.
pub async fn device_peer_id(edge: &edge::Edge, key_file: &Path) -> Result<String, DeviceHubError> {
    let seeds = load_peer_seeds(edge, key_file).await?;
    let peer = defra_node::defra_pinc::peer_id_from_seeds(&seeds).map_err(DeviceHubError::Start)?;
    Ok(peer.as_str().to_owned())
}

/// Run a hub with the relay role at `bind`, under the key kept in
/// `key_file` (created there on first use), so its ticket survives a restart
/// at the same address.
pub async fn run_device_hub(
    edge: &edge::Edge,
    key_file: &Path,
    bind: SocketAddr,
    members: impl IntoIterator<Item = String>,
) -> Result<DeviceHub, DeviceHubError> {
    let scope = edge.scope();
    let scope_edge = scope.edge().clone();
    let key_file = key_file.to_path_buf();
    let seeds = load_peer_seeds(&scope_edge, &key_file).await?;
    let mut config = PincHubConfig::new(seeds, bind);
    config.relay = true;
    let mut members: Vec<_> = members.into_iter().collect();
    members.sort_unstable();
    members.dedup();
    config.members = PincAllowlistConfig::Explicit(members.iter().cloned().collect());
    let (ticket, _, task) = spawn_pinc_hub(config, scope_edge)
        .await
        .map_err(DeviceHubError::Start)?;
    let bind = if bind.port() == 0 {
        let (_, addresses) = defra_node::defra_pinc::parse_public_peer_addr(&ticket)
            .map_err(DeviceHubError::Start)?;
        let port = addresses
            .iter()
            .find_map(|address| {
                address
                    .as_str()
                    .parse::<SocketAddr>()
                    .ok()
                    .map(|socket| socket.port())
            })
            .unwrap_or(0);
        SocketAddr::new(bind.ip(), port)
    } else {
        bind
    };
    Ok(DeviceHub {
        ticket,
        scope,
        task: Some(task),
        edge: edge.clone(),
        key_file,
        bind,
        members,
    })
}

/// The hubs a node names: those `configured` on the command line when there
/// are any, otherwise the hubs its home's devices `listed`, each once, at
/// most [`MAX_HUBS`].
pub fn node_hubs(configured: &[String], listed: &[String]) -> Vec<String> {
    if !configured.is_empty() {
        return configured.to_vec();
    }
    let mut hubs: Vec<String> = Vec::new();
    for hub in listed {
        if hubs.len() == MAX_HUBS {
            break;
        }
        if !hubs.contains(hub) {
            hubs.push(hub.clone());
        }
    }
    hubs
}

#[cfg(test)]
mod tests;
