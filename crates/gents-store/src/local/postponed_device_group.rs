//! The device group check of a backup that still owes requests.
//!
//! A device that was the home's active device when another took over may
//! hold requests the switch voided. While it is a backup they wait, owed,
//! and its provider refuses certified reads of the policy they change, so the
//! device's membership of its account's group cannot be read. Such a device
//! starts with its [`TransportGate`] closed and runs the check once nothing
//! is owed or it is the active device again.

use std::sync::Arc;
use std::time::Duration;

use super::backend_protection::BackendProtectionError;
use crate::config_client::transport_replica::{TransportGate, TransportReplica};

const POLL: Duration = Duration::from_millis(500);

/// Whether the device's node is a backup that owes requests.
#[derive(Clone, Default)]
pub(super) struct Owing {
    #[cfg(any(test, feature = "test-fixtures"))]
    stated: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Owing {
    #[cfg(any(test, feature = "test-fixtures"))]
    pub(super) fn stated(owing: Arc<std::sync::atomic::AtomicBool>) -> Self {
        Self {
            stated: Some(owing),
        }
    }

    pub(super) async fn owes(&self, node: &defra_node::Node) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        if let Some(stated) = &self.stated {
            return stated.load(std::sync::atomic::Ordering::Acquire);
        }
        owes(node).await
    }
}

/// Whether `node` is a backup that owes requests from before a switch. Its
/// provider refuses certified reads of what they change until they are
/// confirmed or the device is active again.
#[cfg(feature = "vera")]
pub async fn owes(node: &defra_node::Node) -> bool {
    use acp::RemotePolicies as _;
    let (Some(hosted), Some(provider)) = (node.embedded_vera(), node.vera_acp()) else {
        return false;
    };
    !hosted.is_active().await
        && provider
            .light_client_status()
            .is_ok_and(|status| status.owed_replays > 0)
}

/// Only a home on an embedded Vera node owes requests.
#[cfg(not(feature = "vera"))]
pub async fn owes(_: &defra_node::Node) -> bool {
    false
}

/// The device's group by its account's certified grant, and on a shared home
/// the transport schema it gates.
pub(super) async fn admit(
    node: &Arc<defra_node::Node>,
    device: &str,
    account: &identity::Did,
    shared: bool,
) -> Result<TransportReplica, BackendProtectionError> {
    let actor = identity::Did::new(device).map_err(|_| BackendProtectionError::WrongNode)?;
    let group = crate::config_client::ConfigAccess::local_as(node.clone(), actor)
        .transport_replica(account)
        .await?
        .ok_or_else(|| BackendProtectionError::DeviceNotAdmitted(account.clone()))?;
    if shared {
        crate::schema::catalog::verify_installed_transport(node)
            .await
            .map_err(|error| BackendProtectionError::Schema(error.into()))?;
    }
    Ok(group)
}

/// A device group check that waits for its node to owe nothing.
pub struct PostponedDeviceGroup {
    pub(super) gate: TransportGate,
    pub(super) device: String,
    pub(super) account: identity::Did,
    pub(super) shared: bool,
    pub(super) owing: Owing,
}

impl PostponedDeviceGroup {
    /// Run the check once the node owes nothing or is the active device.
    /// `Ok` opens what the group gates. An error is the one the check gives
    /// before a start, and the gate stays closed: the device is shut out.
    pub async fn settle(&self, node: &Arc<defra_node::Node>) -> Result<(), BackendProtectionError> {
        loop {
            while self.owing.owes(node).await {
                tokio::time::sleep(POLL).await;
            }
            match admit(node, &self.device, &self.account, self.shared).await {
                Ok(group) => break self.gate.admit(group),
                Err(error) if self.owing.owes(node).await => {
                    tracing::debug!(
                        error = %gents_protocol::error_chain::ErrorChain(&error),
                        "the device group check waits for owed requests again"
                    );
                }
                Err(error) => return Err(error),
            }
        }
        if let Err(error) = node.database().reconcile_document_projector().await {
            tracing::warn!(
                error = %gents_protocol::error_chain::ErrorChain(&error),
                "could not reconcile projected access after the postponed device group check"
            );
        }
        Ok(())
    }

    /// Whether the check has passed.
    pub fn passed(&self) -> bool {
        self.gate.admitted().is_some()
    }
}
