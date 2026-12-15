//! The devices a shared home's running node admits follow the list the home
//! stores (`DeviceList` in the Lean model, `tla/DeviceListSync.tla`).
//!
//! The stored list is written first: every start configures the node with
//! it, so a process that ends between the write and the node's answer starts
//! again on the stored list. The running node is then handed the list until
//! it holds it.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use gents_store::local::document_acp::{
    embedded_vera, DocumentAcpError, HomeDevice, DEPLOYMENT_RECORD,
};
use serde::{Deserialize, Serialize};
use vera_embedded::Device;

use super::devices::DeviceList;
use super::Result;

/// How the home's node answered a new device list.
///
/// External premise: `HostError::DevicesElapsed` is a set the node did not
/// answer within its deadline, after which it may hold either list and
/// asking again sets it; `HostError::Devices` leaves the list the node held;
/// every other error of the call is of a node that no longer runs.
pub(crate) fn set_outcome(error: &defra_node::Error) -> SetOutcome {
    use vera_embedded::{DeviceRefusal, HostError};
    match error {
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::DevicesElapsed(
            _,
        ))) => SetOutcome::Elapsed,
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(
            DeviceRefusal::Stopped,
        ))) => SetOutcome::Stopped,
        defra_node::Error::EmbeddedVera(vera_embedded::Error::Host(HostError::Devices(_))) => {
            SetOutcome::Refused
        }
        _ => SetOutcome::Stopped,
    }
}

/// `DeviceList.SetOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SetOutcome {
    Taken,
    Elapsed,
    Refused,
    Stopped,
}

/// `DeviceList.Next`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Next {
    Settled,
    Again,
    Withdraw,
}

/// `DeviceList.afterSet`.
pub(crate) fn after_set(outcome: SetOutcome) -> Next {
    match outcome {
        SetOutcome::Taken => Next::Settled,
        SetOutcome::Elapsed => Next::Again,
        SetOutcome::Refused | SetOutcome::Stopped => Next::Withdraw,
    }
}

const RETRY_BASE: Duration = Duration::from_millis(250);
const RETRY_CEILING: Duration = Duration::from_secs(30);

/// `DeviceList.retryDelayMs`.
pub(crate) fn retry_delay(attempt: u32) -> Duration {
    RETRY_BASE
        .checked_mul(2_u32.saturating_pow(attempt))
        .map_or(RETRY_CEILING, |delay| delay.min(RETRY_CEILING))
}

async fn read_devices(data: &Path) -> Result<Vec<HomeDevice>> {
    let data = data.to_path_buf();
    let path = data.join(DEPLOYMENT_RECORD);
    nuclei::task::spawn_blocking(move || DeviceList::of(&data).read())
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })?
}

async fn replace_device(data: &Path, device: HomeDevice) -> Result<Option<HomeDevice>> {
    let data = data.to_path_buf();
    let path = data.join(DEPLOYMENT_RECORD);
    nuclei::task::spawn_blocking(move || DeviceList::of(&data).replace(device))
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })?
}

async fn restore_device(data: &Path, key: String, previous: Option<HomeDevice>) -> Result<()> {
    let data = data.to_path_buf();
    let path = data.join(DEPLOYMENT_RECORD);
    nuclei::task::spawn_blocking(move || DeviceList::of(&data).restore(&key, previous))
        .join()
        .await
        .map_err(|source| DocumentAcpError::Inspect {
            path,
            source: std::io::Error::other(source.to_string()),
        })?
}

/// Hand `set` the devices the shared home at `data` stores, other than the
/// one whose Node is `own`, until it takes the list the home stores then. A
/// set that is not answered in time is repeated after a growing delay; a
/// refused one, or one on a stopped node, ends with what a person reads of
/// it.
async fn settle<Set, Taking>(data: &Path, own: &str, mut set: Set) -> Result<()>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    let mut attempt = 0;
    loop {
        let handed = read_devices(data).await?;
        let refused = match set(embedded_vera::others(&handed, own)?).await {
            Ok(()) if read_devices(data).await? == handed => return Ok(()),
            Ok(()) => continue,
            Err(error) => error,
        };
        match after_set(set_outcome(&refused)) {
            Next::Settled => return Ok(()),
            Next::Again => {
                tracing::warn!(
                    error = %refused,
                    attempt,
                    "the home's node did not take its device list in time; asking again"
                );
                nuclei::time::sleep(retry_delay(attempt)).await;
                attempt = attempt.saturating_add(1);
            }
            Next::Withdraw => return Err(embedded_vera::devices_refused(refused)),
        }
    }
}

/// List `device` in the shared home at `data`, whose device's Node is `own`,
/// then have `set`, the home's running node, admit it, and return the home's
/// list. A list the node refuses, or does not take before it stops, is
/// restored to its previous entry (or withdrawn if absent).
#[cfg(test)]
pub(super) async fn admit<Set, Taking>(
    data: &Path,
    own: &str,
    device: HomeDevice,
    set: Set,
) -> Result<Vec<HomeDevice>>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    admit_with_previous(data, own, device, set)
        .await
        .map(|(devices, _)| devices)
}

/// [`admit`], also returning any previously listed entry replaced for this
/// device so a caller whose subsequent step fails (such as sealing) can
/// restore the previous list and re-settle the running node.
pub(super) async fn admit_with_previous<Set, Taking>(
    data: &Path,
    own: &str,
    device: HomeDevice,
    set: Set,
) -> Result<(Vec<HomeDevice>, Option<HomeDevice>)>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    let key = device.key.clone();
    let previous = replace_device(data, device).await?;
    match settle(data, own, set).await {
        Ok(()) => Ok((read_devices(data).await?, previous)),
        Err(refused) => {
            restore_device(data, key, previous).await?;
            Err(refused)
        }
    }
}

/// Restore the stored list after a failed post-admission step and re-settle
/// the running node.
pub(super) async fn rollback<Set, Taking>(
    data: &Path,
    own: &str,
    key: String,
    previous: Option<HomeDevice>,
    set: Set,
) -> Result<()>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    restore_device(data, key, previous).await?;
    settle(data, own, set).await
}

/// Take the device with transport key `key` off the stored list of the
/// shared home at `data`, whose device's Node is `own`, and hand `set`, the
/// home's running node, the list without it.
pub(super) async fn withdraw<Set, Taking>(data: &Path, own: &str, key: &str, set: Set) -> Result<()>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    restore_device(data, key.to_owned(), None).await?;
    settle(data, own, set).await
}

#[cfg(test)]
mod tests;
