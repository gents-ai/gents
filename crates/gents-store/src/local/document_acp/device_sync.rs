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

use serde::{Deserialize, Serialize};
use vera_embedded::Device;

use super::devices::DeviceList;
use super::{embedded_vera, HomeDevice, Result};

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
    let stored = DeviceList::of(data);
    let mut attempt = 0;
    loop {
        let handed = stored.read()?;
        let refused = match set(embedded_vera::others(&handed, own)?).await {
            Ok(()) if stored.read()? == handed => return Ok(()),
            Ok(()) => continue,
            Err(error) => error,
        };
        match after_set(embedded_vera::set_outcome(&refused)) {
            Next::Again => {
                tracing::warn!(
                    error = %refused,
                    attempt,
                    "the home's node did not take its device list in time; asking again"
                );
                tokio::time::sleep(retry_delay(attempt)).await;
                attempt = attempt.saturating_add(1);
            }
            Next::Settled | Next::Withdraw => return Err(embedded_vera::devices_refused(refused)),
        }
    }
}

/// List `device` in the shared home at `data`, whose device's Node is `own`,
/// then have `set`, the home's running node, admit it, and return the home's
/// list. A list the node refuses, or does not take before it stops, is
/// stored without `device` again.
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
    let stored = DeviceList::of(data);
    let key = device.key.clone();
    stored.list(device)?;
    match settle(data, own, set).await {
        Ok(()) => stored.read(),
        Err(refused) => {
            stored.withdraw(&key)?;
            Err(refused)
        }
    }
}

/// Take the device with transport key `key` off the stored list of the
/// shared home at `data`, whose device's Node is `own`, and hand `set`, the
/// home's running node, the list without it.
pub(super) async fn withdraw<Set, Taking>(data: &Path, own: &str, key: &str, set: Set) -> Result<()>
where
    Set: FnMut(Vec<Device>) -> Taking,
    Taking: Future<Output = std::result::Result<(), defra_node::Error>>,
{
    DeviceList::of(data).withdraw(key)?;
    settle(data, own, set).await
}

#[cfg(test)]
mod tests;
