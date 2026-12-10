//! The part a device of a shared home records for itself, and how a start
//! settles it with the term the home's node holds (`DeviceRole` in the Lean
//! model, `tla/DeviceRole.tla`).
//!
//! A switch is Vera's: it stores the certificate it accepts in the node's
//! directory before it restarts the node in its new part. The home records
//! the switch pending before it asks Vera, and before a certificate naming
//! another device leaves this one, and records the part once Vera switched.
//! A start tries the pending part first and settles a refusal: a takeover
//! Vera never accepted goes back to the backup it was, a device that another
//! holds a later term than follows that device, and a handover that never
//! issued a certificate is undone.

#![cfg_attr(not(feature = "vera"), allow(dead_code))]

use std::net::SocketAddr;
use std::path::Path;

use serde::{Deserialize, Serialize};

#[cfg(feature = "vera")]
use super::recorded_deployment;
use super::{
    update_deployment, Deployment, DevicePart, DocumentAcpError, Result, SharedDevice,
    VeraConnection,
};

/// A switch of this device's part that began and whose outcome the home has
/// not recorded yet.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "to", rename_all = "lowercase", deny_unknown_fields)]
pub(crate) enum PendingSwitch {
    /// A takeover by this device.
    Active,
    /// A handover to, or a follow of, the device with transport key
    /// `holder`, reached at `active`.
    Backup { holder: String, active: SocketAddr },
}

/// An issued handover certificate whose delivery to `holder` has not yet been
/// confirmed. Persisted before transmission and retained across unconfirmed
/// delivery or restarts so the outgoing device remains fenced and redelivers
/// the exact certificate until the successor confirms or takes over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PendingHandover {
    pub(crate) holder: String,
    pub(crate) term: u64,
    pub(crate) certificate: serde_json::Value,
}

/// `DeviceRole.Part`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Part {
    Active,
    Backup,
}

/// `DeviceRole.Pending`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Pending {
    None,
    ToActive,
    ToBackup,
}

/// `DeviceRole.startPart`.
pub(crate) fn start_part(recorded: Part, pending: Pending) -> Part {
    match pending {
        Pending::None => recorded,
        Pending::ToActive => Part::Active,
        Pending::ToBackup => Part::Backup,
    }
}

/// `DeviceRole.Start`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Start {
    Started,
    NotCertified,
    Superseded,
    HandedOver,
    Other,
}

/// `DeviceRole.Settle`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Settle {
    Keep,
    BackToRecorded,
    FollowHolder,
    Resume,
    Fail,
}

/// `DeviceRole.settle`.
pub(crate) fn settle(recorded: Part, pending: Pending, start: Start) -> Settle {
    match (start_part(recorded, pending), start) {
        (_, Start::Started) => Settle::Keep,
        (Part::Active, Start::NotCertified) if recorded == Part::Backup => Settle::BackToRecorded,
        (Part::Active, Start::Superseded) => Settle::FollowHolder,
        (Part::Active, Start::HandedOver) if pending == Pending::None => Settle::Resume,
        _ => Settle::Fail,
    }
}

fn part_of(device: &SharedDevice) -> Option<Part> {
    match device {
        SharedDevice::Active => Some(Part::Active),
        SharedDevice::Backup { .. } => Some(Part::Backup),
        SharedDevice::ExternalHost { .. } | SharedDevice::ExternalFollower { .. } => None,
    }
}

fn pending_of(pending: Option<&PendingSwitch>) -> Pending {
    match pending {
        None => Pending::None,
        Some(PendingSwitch::Active) => Pending::ToActive,
        Some(PendingSwitch::Backup { .. }) => Pending::ToBackup,
    }
}

/// The part `deployment`'s recorded connection and pending switch name.
pub(super) fn parts(deployment: &Deployment) -> Option<(Part, Pending)> {
    match &deployment.connection {
        VeraConnection::Shared { device, .. } => {
            Some((part_of(device)?, pending_of(deployment.pending.as_ref())))
        }
        VeraConnection::Solo { .. } => None,
    }
}

/// The connection the home `deployment` describes starts its node in: the
/// pending switch's part when one is recorded (`DeviceRole.startPart`).
pub(super) fn starting(deployment: &Deployment) -> VeraConnection {
    let Some((recorded, pending_kind)) = parts(deployment) else {
        return deployment.connection.clone();
    };
    let VeraConnection::Shared { account, device } = &deployment.connection else {
        return deployment.connection.clone();
    };
    let target = match (
        start_part(recorded, pending_kind),
        deployment.pending.as_ref(),
    ) {
        (Part::Active, _) => SharedDevice::Active,
        (Part::Backup, Some(PendingSwitch::Backup { active, .. })) => {
            SharedDevice::Backup { active: *active }
        }
        (Part::Backup, _) => device.clone(),
    };
    VeraConnection::Shared {
        account: account.clone(),
        device: target,
    }
}

/// Change the record of the shared home at `data` with `change`, whole or
/// not at all, under the home's single record lock.
fn rewrite(data: &Path, change: impl FnOnce(&mut Deployment) -> Result<()>) -> Result<()> {
    let _ = update_deployment(data, |deployment| {
        if parts(deployment).is_none() {
            return Err(DocumentAcpError::NotShared);
        }
        change(deployment)?;
        Ok(Some(()))
    })?;
    Ok(())
}

/// Before this device of the shared home at `data` asks Vera to switch, or
/// lets a certificate naming another device leave it: record `pending`.
pub(crate) fn begin(data: &Path, pending: PendingSwitch) -> Result<()> {
    rewrite(data, |deployment| {
        deployment.pending = Some(pending);
        Ok(())
    })
}

/// Before this device transmits an issued handover certificate to its
/// successor: atomically record both the `PendingSwitch::Backup` fence and
/// `handover` for crash-safe redelivery.
#[cfg(feature = "vera")]
pub(crate) fn begin_handover(
    data: &Path,
    pending: PendingSwitch,
    handover: PendingHandover,
) -> Result<()> {
    rewrite(data, |deployment| {
        deployment.pending = Some(pending);
        deployment.pending_handover = Some(handover);
        Ok(())
    })
}

/// Once Vera runs this device of the shared home at `data` as `device`:
/// atomically record the part, drop the pending switch, and update the
/// informational active holder in `deployment.devices` when `holder_key` is
/// supplied. Any unconfirmed `pending_handover` is preserved for redelivery
/// unless this device became Active or it is cleared explicitly.
pub(crate) fn finish_with_holder(
    data: &Path,
    device: SharedDevice,
    holder_key: Option<&str>,
) -> Result<()> {
    rewrite(data, |deployment| {
        let VeraConnection::Shared {
            device: recorded, ..
        } = &mut deployment.connection
        else {
            return Err(DocumentAcpError::NotShared);
        };
        if matches!(device, SharedDevice::Active) {
            deployment.pending_handover = None;
        }
        *recorded = device;
        deployment.pending = None;
        if let Some(holder_key) = holder_key {
            for listed in &mut deployment.devices {
                listed.part = if listed.key == holder_key {
                    DevicePart::Active
                } else {
                    DevicePart::Backup
                };
            }
        }
        Ok(())
    })
}

/// Drop the pending switch (and any unissued/refused pending handover) of the
/// shared home at `data`, keeping its recorded part.
pub(crate) fn abandon(data: &Path) -> Result<()> {
    rewrite(data, |deployment| {
        deployment.pending = None;
        deployment.pending_handover = None;
        Ok(())
    })
}

/// Read any journaled handover certificate awaiting confirmed delivery.
#[cfg(feature = "vera")]
pub(crate) fn pending_handover(data: &Path) -> Result<Option<PendingHandover>> {
    Ok(recorded_deployment(data)?.and_then(|deployment| deployment.pending_handover))
}

/// Clear a journaled handover certificate once delivery to its successor is
/// confirmed or superseded by `settled_term`.
#[cfg(feature = "vera")]
pub(crate) fn clear_pending_handover(data: &Path, settled_term: u64) -> Result<()> {
    let _ = update_deployment(data, |deployment| {
        let clear = deployment
            .pending_handover
            .as_ref()
            .is_some_and(|pending| pending.term <= settled_term);
        if !clear {
            return Ok(None);
        }
        deployment.pending_handover = None;
        Ok(Some(()))
    })?;
    Ok(())
}

#[cfg(feature = "vera")]
mod start;
#[cfg(feature = "vera")]
pub(crate) use start::{settle_learned_holder, settle_refused, settle_started};

#[cfg(all(test, feature = "vera"))]
mod tests;
