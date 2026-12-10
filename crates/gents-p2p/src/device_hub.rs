//! The hub an always-on device runs for its account's other devices, and
//! which hubs a node names.
//!
//! Topic messages, among them the key exchange of encrypted documents, reach
//! peers only through a hub, and two devices that cannot reach each other
//! directly meet through one. An always-on device runs one in process with
//! the relay role, and a shared home's device list names it, so the
//! account's other devices use it without configuration. A hub named on the
//! command line replaces the listed ones.

use std::net::SocketAddr;
use std::path::Path;

use defra_node::defra_pinc::{load_or_generate_seed, PincAllowlistConfig};
use defra_node::{spawn_pinc_hub, PincHubConfig};

/// The most hubs a node names.
pub const MAX_HUBS: usize = 4;

#[derive(Debug, thiserror::Error)]
pub enum DeviceHubError {
    #[error("this device could not start relaying for the account's other devices")]
    Runtime(#[source] edge::EdgeError),
    #[error("this device could not start relaying for the account's other devices")]
    Start(#[source] defra_node::defra_pinc::Error),
}

/// A hub this device runs. It stops when [`stop`](Self::stop) is called or
/// when dropped.
pub struct DeviceHub {
    ticket: String,
    scope: edge::Scope,
    task: Option<edge::Task<()>>,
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
        self.scope.close();
        if let Some(task) = self.task.take() {
            let _ = task.await;
        }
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

/// Read or create a file-backed PINC identity and return its public peer ID.
pub async fn device_peer_id(edge: &edge::Edge, key_file: &Path) -> Result<String, DeviceHubError> {
    let key_file = key_file.to_path_buf();
    edge.spawn(async move {
        let seed = load_or_generate_seed(Some(&key_file)).await?;
        Ok(hex::encode(
            ed25519_dalek::SigningKey::from_bytes(&seed)
                .verifying_key()
                .as_bytes(),
        ))
    })
    .await
    .map_err(DeviceHubError::Runtime)?
    .map_err(DeviceHubError::Start)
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
    let edge = scope.edge().clone();
    let key_file = key_file.to_path_buf();
    let seed = edge
        .spawn(async move { load_or_generate_seed(Some(&key_file)).await })
        .await
        .map_err(DeviceHubError::Runtime)?
        .map_err(DeviceHubError::Start)?;
    let mut config = PincHubConfig::new(seed, bind);
    config.relay = true;
    config.members = PincAllowlistConfig::Explicit(members.into_iter().collect());
    let (ticket, _, task) = spawn_pinc_hub(config, edge)
        .await
        .map_err(DeviceHubError::Start)?;
    Ok(DeviceHub {
        ticket,
        scope,
        task: Some(task),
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
