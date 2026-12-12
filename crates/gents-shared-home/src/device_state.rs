//! The account's devices as the deployment's finalized state lists them
//! (`DeviceList.counts` and `DeviceList.afterAdminister` in the Lean model,
//! `tla/DeviceListSync.tla`).
//!
//! Only the account key changes the list: the home's node names the
//! administrative request, the account's own client signs it, and the
//! active device's node sends it. The list the home stores stays the address
//! book and the devices its node admits before the state lists them.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gents_store::config_client::ConfigAccess;
use gents_store::local::document_acp::{
    embedded_vera, recorded_deployment, DocumentAcpError, HomeDevice, VeraConnection,
};
use nuclei::sync::Mutex;
use serde::{Deserialize, Serialize};
use vera_embedded::{
    DeviceChange, DeviceSet, HostError, OperatorApproval, PublicKey, SignedAdministrativeRequest,
};

use super::devices::DeviceList;
use super::{device_sync, Result};

/// How long an administrative request the account signs stays valid: the
/// bound on sending it again.
const REQUEST_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct MembershipChanges(pub(super) Arc<Mutex<()>>);

pub(super) fn membership_changes(node: &Arc<defra_node::Node>) -> Arc<MembershipChanges> {
    gents_store::node_extension::attached_or_default(node)
}

/// `DeviceList.StateRecord`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum StateRecord {
    Listed,
    Removed,
    None,
}

/// `DeviceList.counts`.
pub(crate) fn counts(record: StateRecord) -> bool {
    match record {
        StateRecord::Listed | StateRecord::None => true,
        StateRecord::Removed => false,
    }
}

/// `DeviceList.AdministerOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AdministerOutcome {
    Applied,
    Unanswered,
    Refused,
    Stopped,
}

/// `DeviceList.AdministerNext`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AdministerNext {
    Settled,
    Resend,
    Withdraw,
    Leave,
}

/// `DeviceList.afterAdminister`.
pub(crate) fn after_administer(outcome: AdministerOutcome, expired: bool) -> AdministerNext {
    match (outcome, expired) {
        (AdministerOutcome::Applied, _) => AdministerNext::Settled,
        (AdministerOutcome::Unanswered, false) => AdministerNext::Resend,
        (AdministerOutcome::Unanswered, true) | (AdministerOutcome::Stopped, _) => {
            AdministerNext::Leave
        }
        (AdministerOutcome::Refused, _) => AdministerNext::Withdraw,
    }
}

/// `DeviceList.Earlier`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Earlier {
    None,
    SameKey,
    OtherKey,
}

/// `DeviceList.removesEarlier`.
pub(crate) fn removes_earlier(earlier: Earlier, listed: bool) -> bool {
    matches!((earlier, listed), (Earlier::OtherKey, true))
}

/// How the home's node answered a send of an administrative request.
///
/// External premise: `HostedNode::administer` returns success for a resend
/// of a device change that applied, fails with
/// `HostError::AdministrationRefused` for a request the deployment refused
/// whose change its state does not show, and with
/// `HostError::Administration` when no verified receipt came within its
/// deadline, after which the request may still apply; every other error is
/// of a node that no longer runs.
pub(crate) fn administer_outcome(
    answer: &std::result::Result<(), vera_embedded::Error>,
) -> AdministerOutcome {
    match answer {
        Ok(()) => AdministerOutcome::Applied,
        Err(vera_embedded::Error::Host(HostError::AdministrationRefused(_))) => {
            AdministerOutcome::Refused
        }
        Err(vera_embedded::Error::Host(HostError::Administration(_))) => {
            AdministerOutcome::Unanswered
        }
        Err(_) => AdministerOutcome::Stopped,
    }
}

/// What the state holds of the device with transport key `key`; none while
/// the node has not read the state.
pub(super) fn record_of(state: Option<&DeviceSet>, key: &[u8; 32]) -> StateRecord {
    match state.and_then(|state| state.get(key)) {
        None => StateRecord::None,
        Some(entry) if entry.removed.is_some() => StateRecord::Removed,
        Some(_) => StateRecord::Listed,
    }
}

pub(super) fn key_bytes(key: &PublicKey) -> Result<[u8; 32]> {
    <[u8; 32]>::try_from(key.as_ref()).map_err(|_| DocumentAcpError::DevicesDamaged)
}

/// Whether `state` shows `change` made.
fn shows(state: &DeviceSet, change: &DeviceChange) -> Result<bool> {
    let (key, listed) = match change {
        DeviceChange::Add(key) => (key, true),
        DeviceChange::Remove(key) => (key, false),
    };
    Ok((record_of(Some(state), &key_bytes(key)?) == StateRecord::Listed) == listed)
}

/// A device change that did not settle, with what follows for the device
/// in the home's stored list.
#[derive(Debug)]
pub(crate) struct Unsettled {
    pub(crate) next: AdministerNext,
    pub(crate) error: DocumentAcpError,
}

impl From<DocumentAcpError> for Unsettled {
    fn from(error: DocumentAcpError) -> Self {
        Self {
            next: AdministerNext::Leave,
            error,
        }
    }
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The account's approval of `signed`'s request, by the account's own
/// client `owner`: the account is the deployment's only operator.
async fn approved(
    owner: &ConfigAccess,
    account: &identity::Did,
    request: vera_embedded::AdministrativeRequest,
) -> Result<SignedAdministrativeRequest> {
    let digest = request
        .signing_digest()
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    let signature = owner
        .sign_as_account(account, &digest)
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    Ok(SignedAdministrativeRequest {
        request,
        approvals: vec![OperatorApproval {
            signer: 0,
            signature: hex::encode(signature),
            webauthn: None,
        }],
    })
}

/// Send `signed` through the active device's `hosted` node until the
/// deployment applied it, resending it while no receipt comes and it has
/// not expired.
pub(crate) async fn administer(
    hosted: &defra_node::EmbeddedVeraNode,
    signed: &SignedAdministrativeRequest,
) -> std::result::Result<(), Unsettled> {
    let mut attempt = 0;
    loop {
        let answer = hosted.administer(signed).await;
        let outcome = administer_outcome(&answer);
        let Err(error) = answer else {
            return Ok(());
        };
        let expired = now() >= signed.request.expires_at;
        match after_administer(outcome, expired) {
            AdministerNext::Settled => return Ok(()),
            AdministerNext::Resend => {
                tracing::warn!(
                    %error,
                    attempt,
                    "the change to the account's devices was not confirmed; sending it again"
                );
                nuclei::time::sleep(device_sync::retry_delay(attempt)).await;
                attempt = attempt.saturating_add(1);
            }
            next @ AdministerNext::Withdraw => {
                return Err(Unsettled {
                    next,
                    error: DocumentAcpError::DevicesNotChanged(Box::new(error)),
                })
            }
            next @ AdministerNext::Leave => {
                return Err(Unsettled {
                    next,
                    error: match outcome {
                        AdministerOutcome::Stopped => DocumentAcpError::HomeStopped,
                        _ => DocumentAcpError::DevicesChangeUnconfirmed,
                    },
                })
            }
        }
    }
}

/// Have the account make `change` to the device list of the shared home
/// whose active device runs `node`, approved by the account's own client
/// `owner`, and return once the state shows it. A change the state shows
/// already is not sent again.
pub(crate) async fn change(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    change: DeviceChange,
) -> std::result::Result<(), Unsettled> {
    if !owner.signs_as_account(account) {
        return Err(DocumentAcpError::AccountKeyElsewhere.into());
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    match &change {
        DeviceChange::Add(_) => {
            // Fail closed when Vera's authoritative device set cannot be read,
            // and never admit a key that would push finalized voters above the
            // modeled 3-device quorum cap (`DeviceList.canAdmitDevice`).
            let state = hosted
                .devices()
                .await
                .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
            if shows(&state, &change)? {
                return Ok(());
            }
            if !super::devices::can_admit_device(state.listed().count(), false) {
                return Err(DocumentAcpError::TooManyDevices.into());
            }
        }
        DeviceChange::Remove(_) => {
            if let Ok(state) = hosted.devices().await {
                if shows(&state, &change)? {
                    return Ok(());
                }
            }
        }
    }
    let request = hosted
        .device_request(change, now() + REQUEST_LIFETIME.as_secs())
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    administer(hosted, &approved(owner, account, request).await?).await
}

/// Once the state lists `device`, paired again: have the account remove
/// every key an earlier pairing gave it that the state still lists. A
/// removal that does not settle is reported and left; the home keeps the
/// key with the device's entry, and the next pairing of the device removes
/// it.
pub(crate) async fn remove_replaced(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    device: &HomeDevice,
) {
    for replaced in &device.replaced {
        let earlier = if *replaced == device.key {
            Earlier::SameKey
        } else {
            Earlier::OtherKey
        };
        if !removes_earlier(earlier, true) {
            continue;
        }
        let removed = match embedded_vera::device_key(replaced) {
            Ok(key) => change(node, owner, account, DeviceChange::Remove(key)).await,
            Err(error) => Err(error.into()),
        };
        if let Err(unsettled) = removed {
            tracing::warn!(
                error = %unsettled.error,
                key = %replaced,
                "a key an earlier pairing gave this device is still listed in the home's state"
            );
        }
    }
}

/// The account of the shared home at `data`.
fn account_of(data: &Path) -> Result<identity::Did> {
    match recorded_deployment(data)?.map(|deployment| deployment.connection) {
        Some(VeraConnection::Shared { account, device }) if !device.is_external() => Ok(account),
        Some(VeraConnection::Shared { .. }) => Err(DocumentAcpError::OnExternalCluster),
        _ => Err(DocumentAcpError::NotShared),
    }
}

/// On the active device of the shared home at `data`, whose running node is
/// `node`: have the account, through its own client `owner`, make `change`
/// to the account's devices. A change the home's state shows already
/// succeeds without being sent.
pub async fn change_device(
    data: &Path,
    node: &defra_node::Node,
    owner: &ConfigAccess,
    change: DeviceChange,
) -> Result<()> {
    self::change(node, owner, &account_of(data)?, change)
        .await
        .map_err(|unsettled| unsettled.error)
}

/// On the active device of the shared home at `data`, whose running node is
/// `node`: have the account, through its own client `owner`, remove the
/// device with transport key `key` (lowercase hexadecimal) — together with any
/// earlier keys recorded for that device — from Vera and revoke its transport
/// grants. The stored entry is kept until every key removal and grant
/// revocation settles so the account can retry with the same key after an
/// interruption.
///
/// Trust limit: every paired backup receives the deployment's shared validator
/// export so it can take over as active. Removing a device revokes its voting
/// authority in Vera state and its DefraDB transport grants, but cannot erase
/// a validator export a compromised device already copied; excluding a
/// compromised former device from signing under the old consensus key requires
/// rotating to a fresh deployment.
pub async fn remove_device(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let (data, node, owner, key) = (data.to_owned(), node.clone(), owner.clone(), key.to_owned());
    let (done_tx, done_rx) = nuclei::sync::oneshot::channel();
    nuclei::spawn(async move {
        let outcome = async move {
            let changes = membership_changes(&node);
            let _changing = changes.0.lock().await;
            revoke(&data, &node, &owner, &key).await
        }
        .await;
        let _ = done_tx.send(outcome);
    })
    .detach();
    done_rx.await.map_err(|_| {
        DocumentAcpError::DevicesNotChanged(Box::new(std::io::Error::other(
            "device removal task did not complete",
        )))
    })?
}

async fn revoke(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let removed = embedded_vera::device_key(key)?;
    let listed_entry = DeviceList::of(data)
        .read()?
        .into_iter()
        .find(|device| device.key == key);
    let Some(device) = listed_entry else {
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let in_vera = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        let raw = key_bytes(&removed)?;
        if in_vera.listed().any(|listed| listed == raw) {
            return Err(DocumentAcpError::DevicesDamaged);
        }
        return Ok(());
    };
    let mut keys_to_remove = vec![removed];
    for replaced in &device.replaced {
        if replaced != key {
            keys_to_remove.push(embedded_vera::device_key(replaced)?);
        }
    }
    let account = account_of(data)?;
    let scope = recorded_deployment(data)?
        .and_then(|deployment| deployment.transport)
        .filter(|scope| scope.account == account)
        .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    if device.node.is_empty() {
        return Err(DocumentAcpError::DevicesDamaged);
    }
    let did = identity::Did::new(&device.node).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    let grants = Some((scope, did, device.node_document));
    for target_key in keys_to_remove {
        change_device(data, node, owner, DeviceChange::Remove(target_key)).await?;
    }
    if let Some((scope, did, document)) = grants {
        let result = match document {
            Some(document) => {
                let signer = owner
                    .client_signer()
                    .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
                gents_store::config_client::transport_sentinel::revoke_device_grants(
                    node, &scope, &document, &did, &signer,
                )
                .await
            }
            None => owner
                .set_shared_device_membership(&scope.group, &did, false)
                .await
                .map(|_| ()),
        };
        result.map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
    }
    let own = node
        .node_identity_did()
        .ok_or(DocumentAcpError::Unavailable)?;
    device_sync::withdraw(data, own, key, |devices| {
        node.set_embedded_vera_devices(devices)
    })
    .await
}

/// The devices of the shared home at `data` whose node is `node`: the
/// stored ones that count (`DeviceList.counts`) by the state the node has
/// read, all of them before it read any.
pub async fn home_devices(data: &Path, node: &defra_node::Node) -> Result<Vec<HomeDevice>> {
    let stored = DeviceList::of(data).read()?;
    let state = match node.embedded_vera() {
        Some(hosted) => hosted.devices().await.ok(),
        None => None,
    };
    stored
        .into_iter()
        .filter_map(|device| {
            match hex::decode(&device.key)
                .ok()
                .and_then(|bytes| <[u8; 32]>::try_from(bytes).ok())
            {
                Some(key) => counts(record_of(state.as_ref(), &key)).then_some(Ok(device)),
                None => Some(Err(DocumentAcpError::DevicesDamaged)),
            }
        })
        .collect()
}

#[cfg(test)]
pub(super) mod tests;
