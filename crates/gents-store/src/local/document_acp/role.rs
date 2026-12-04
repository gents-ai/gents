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

use super::DEPLOYMENT_RECORD;
use super::{
    recorded_deployment, Deployment, DocumentAcpError, Result, SharedDevice, VeraConnection,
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
        VeraConnection::Solo => None,
    }
}

/// The connection the home `deployment` describes starts its node in: the
/// pending switch's part when one is recorded (`DeviceRole.startPart`).
pub(super) fn starting(deployment: &Deployment) -> VeraConnection {
    let (VeraConnection::Shared { account, device }, Some(pending)) =
        (&deployment.connection, deployment.pending.as_ref())
    else {
        return deployment.connection.clone();
    };
    let device = match (pending, device) {
        (PendingSwitch::Active, _) => SharedDevice::Active,
        (PendingSwitch::Backup { active, .. }, _) => SharedDevice::Backup { active: *active },
    };
    VeraConnection::Shared {
        account: account.clone(),
        device,
    }
}

/// Change the record of the shared home at `data` with `change`, whole or
/// not at all.
fn rewrite(data: &Path, change: impl FnOnce(&mut Deployment) -> Result<()>) -> Result<()> {
    let path = data.join(DEPLOYMENT_RECORD);
    let mut deployment = recorded_deployment(data)?
        .ok_or_else(|| DocumentAcpError::DeploymentMissing { path: path.clone() })?;
    if parts(&deployment).is_none() {
        return Err(DocumentAcpError::NotShared);
    }
    change(&mut deployment)?;
    super::rewrite(data, &deployment).map_err(|source| DocumentAcpError::Inspect { path, source })
}

/// Before this device of the shared home at `data` asks Vera to switch, or
/// lets a certificate naming another device leave it: record `pending`.
pub(crate) fn begin(data: &Path, pending: PendingSwitch) -> Result<()> {
    rewrite(data, |deployment| {
        deployment.pending = Some(pending);
        Ok(())
    })
}

/// Once Vera runs this device of the shared home at `data` as `device`:
/// record the part and drop a pending switch.
pub(crate) fn finish(data: &Path, device: SharedDevice) -> Result<()> {
    rewrite(data, |deployment| {
        let VeraConnection::Shared {
            device: recorded, ..
        } = &mut deployment.connection
        else {
            return Err(DocumentAcpError::NotShared);
        };
        *recorded = device;
        deployment.pending = None;
        Ok(())
    })
}

/// Drop the pending switch of the shared home at `data`, its part as
/// recorded.
pub(crate) fn abandon(data: &Path) -> Result<()> {
    rewrite(data, |deployment| {
        deployment.pending = None;
        Ok(())
    })
}

#[cfg(feature = "vera")]
mod start;
#[cfg(feature = "vera")]
pub(crate) use start::{settle_refused, settle_started};

#[cfg(all(test, feature = "vera"))]
mod tests;
