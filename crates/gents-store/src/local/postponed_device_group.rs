//! The device group check of a backup that still owes requests.
//!
//! A device that was the home's active device when another took over may
//! hold requests the switch voided. While it is a backup they wait, owed,
//! and its provider refuses certified reads of the policy they change, so the
//! device's membership of its account's group cannot be read. Such a device
//! starts with its [`TransportGate`] closed and runs the check once nothing
//! is owed or it is the active device again (`PostponedDeviceGroup` in Lean
//! and `tla/PostponedDeviceGroup.tla`).

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::backend_protection::BackendProtectionError;
use crate::config_client::transport_replica::{TransportGate, TransportReplica};

const POLL: Duration = Duration::from_millis(500);

/// `PostponedDeviceGroup.BeforeProbe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BeforeProbe {
    Wait,
    Probe,
}

/// `PostponedDeviceGroup.AfterRefusal`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum AfterRefusal {
    Retry,
    Fail,
}

/// `PostponedDeviceGroup.beforeProbe`: sleep without hammering `admit` while
/// this device is still a backup with owed replays; once active (or nothing is
/// owed), probe `admit` so the provider runs `terms::check_with` and clears
/// any remaining deferral.
fn before_probe(hosted_active: bool, provider_owes: bool) -> BeforeProbe {
    if !hosted_active && provider_owes {
        BeforeProbe::Wait
    } else {
        BeforeProbe::Probe
    }
}

/// `PostponedDeviceGroup.afterRefusal`: if `admit` fails while the provider
/// still reports `owed_replays > 0`, sleep and retry even if `hosted.is_active`
/// has already flipped to `true` before the light client observes the new
/// active term. Once `owed_replays == 0`, fail closed.
fn after_refusal(_hosted_active: bool, provider_owes: bool) -> AfterRefusal {
    if provider_owes {
        AfterRefusal::Retry
    } else {
        AfterRefusal::Fail
    }
}

/// Whether the device's node still owes requests.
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

    async fn hosted_active(&self, node: &defra_node::Node) -> bool {
        #[cfg(any(test, feature = "test-fixtures"))]
        if self.stated.is_some() {
            return false;
        }
        hosted_is_active(node).await
    }
}

#[cfg(feature = "vera")]
async fn hosted_is_active(node: &defra_node::Node) -> bool {
    match node.embedded_vera() {
        Some(hosted) => hosted.is_active().await,
        None => false,
    }
}

#[cfg(not(feature = "vera"))]
async fn hosted_is_active(_: &defra_node::Node) -> bool {
    false
}

/// Whether `node`'s Vera provider currently defers certified reads because
/// requests from before a switch are still owed (`owed_replays > 0`).
#[cfg(feature = "vera")]
pub async fn owes(node: &defra_node::Node) -> bool {
    use acp::RemotePolicies as _;
    let (Some(_hosted), Some(provider)) = (node.embedded_vera(), node.vera_acp()) else {
        return false;
    };
    provider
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
            while before_probe(
                self.owing.hosted_active(node).await,
                self.owing.owes(node).await,
            ) == BeforeProbe::Wait
            {
                nuclei::time::sleep(POLL).await;
            }
            match admit(node, &self.device, &self.account, self.shared).await {
                Ok(group) => break self.gate.admit(group),
                Err(error) => {
                    match after_refusal(
                        self.owing.hosted_active(node).await,
                        self.owing.owes(node).await,
                    ) {
                        AfterRefusal::Retry => {
                            tracing::debug!(
                                error = %gents_protocol::error_chain::ErrorChain(&error),
                                "the device group check waits for owed requests again"
                            );
                            nuclei::time::sleep(POLL).await;
                        }
                        AfterRefusal::Fail => return Err(error),
                    }
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn before_probe_matches_the_lean_model() {
        gents_lean_vocab::families::postponed_device_group_before_probe::replay::<BeforeProbe>(
            |i| before_probe(i.hosted_active, i.provider_owes),
        );
    }

    #[test]
    fn after_refusal_matches_the_lean_model() {
        gents_lean_vocab::families::postponed_device_group_after_refusal::replay::<AfterRefusal>(
            |i| after_refusal(i.hosted_active, i.provider_owes),
        );
    }
}
