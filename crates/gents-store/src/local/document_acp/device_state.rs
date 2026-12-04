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

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;
use vera_embedded::{
    AdministrativeCommand, AdministrativeRequest, DeviceChange, DeviceSet, HostError,
    OperatorApproval, PublicKey, SignedAdministrativeRequest,
};

use super::devices::DeviceList;
use super::{
    device_sync, embedded_vera, recorded_deployment, DocumentAcpError, HomeDevice, Result,
    VeraConnection,
};
use crate::config_client::ConfigAccess;

/// How long an administrative request the account signs stays valid: the
/// bound on sending it again.
const REQUEST_LIFETIME: Duration = Duration::from_secs(600);

#[derive(Default)]
pub(super) struct MembershipChanges(pub(super) Arc<Mutex<()>>);

pub(super) fn membership_changes(node: &Arc<defra_node::Node>) -> Arc<MembershipChanges> {
    crate::node_extension::attached_or_default(node)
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
pub(crate) fn administer_outcome(answer: &std::result::Result<(), HostError>) -> AdministerOutcome {
    match answer {
        Ok(()) => AdministerOutcome::Applied,
        Err(HostError::AdministrationRefused(_)) => AdministerOutcome::Refused,
        Err(HostError::Administration(_)) => AdministerOutcome::Unanswered,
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

/// The host's original request, kept between preparing a change and receiving
/// the client's signature. Its genesis, sequence, command and expiry cannot
/// be substituted by the response.
pub struct PreparedDeviceChange {
    account: identity::Did,
    request: AdministrativeRequest,
}

impl PreparedDeviceChange {
    pub(super) fn recorded(account: identity::Did, request: AdministrativeRequest) -> Self {
        Self { account, request }
    }

    pub fn request(&self) -> &AdministrativeRequest {
        &self.request
    }
}

async fn prepare_change(
    hosted: &defra_node::EmbeddedVeraNode,
    account: &identity::Did,
    change: DeviceChange,
) -> Result<Option<PreparedDeviceChange>> {
    if let Ok(state) = hosted.devices().await {
        if shows(&state, &change)? {
            return Ok(None);
        }
    }
    let request = hosted
        .device_request(change, now() + REQUEST_LIFETIME.as_secs())
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    Ok(Some(PreparedDeviceChange {
        account: account.clone(),
        request,
    }))
}

/// Prepare the exact change on the active host. An observed change that
/// already holds needs no request or signature.
pub async fn prepare_device_change(
    data: &Path,
    node: &defra_node::Node,
    change: DeviceChange,
) -> Result<Option<PreparedDeviceChange>> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if !hosted.is_active().await {
        return Err(DocumentAcpError::NotActive);
    }
    prepare_change(hosted, &account_of(data)?, change).await
}

/// Sign the host's request on the Account client after matching the intended
/// deployment and device change. Only the signed request goes back to the host.
pub async fn sign_device_change(
    owner: &ConfigAccess,
    account: &identity::Did,
    genesis_id: [u8; 32],
    change: &DeviceChange,
    request: &AdministrativeRequest,
) -> Result<SignedAdministrativeRequest> {
    if !owner.signs_as_account(account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let command = match change {
        DeviceChange::Add(key) => AdministrativeCommand::AddDevice(key_bytes(key)?),
        DeviceChange::Remove(key) => AdministrativeCommand::RemoveDevice(key_bytes(key)?),
    };
    if request.genesis_id != genesis_id || request.command != command {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    }
    let digest = request
        .signing_digest()
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    let signature = owner
        .sign_as_account(account, &digest)
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    Ok(SignedAdministrativeRequest {
        request: request.clone(),
        approvals: vec![OperatorApproval {
            signer: 0,
            signature: hex::encode(signature),
            webauthn: None,
        }],
    })
}

pub(super) fn verify_change(
    hosted: &defra_node::EmbeddedVeraNode,
    prepared: &PreparedDeviceChange,
    signed: &SignedAdministrativeRequest,
) -> Result<()> {
    if signed.request != prepared.request || hosted.genesis_id() != prepared.request.genesis_id {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    }
    let [approval] = signed.approvals.as_slice() else {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    };
    if approval.signer != 0 || approval.webauthn.is_some() {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    }
    let signature =
        hex::decode(&approval.signature).map_err(|_| DocumentAcpError::DeviceApprovalMismatch)?;
    let digest = prepared
        .request
        .signing_digest()
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    let verified =
        crate::identity::verify_did_signature(prepared.account.as_str(), &digest, &signature)
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    if !verified {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    }
    Ok(())
}

pub(super) async fn apply_change(
    hosted: &defra_node::EmbeddedVeraNode,
    prepared: &PreparedDeviceChange,
    signed: &SignedAdministrativeRequest,
) -> std::result::Result<(), Unsettled> {
    verify_change(hosted, prepared, signed)?;
    administer(hosted, signed).await
}

/// Submit the Account's authorization on the host that prepared the change.
/// Verify it before allowing Vera's idempotent submission to report success.
pub async fn apply_device_change(
    data: &Path,
    node: &defra_node::Node,
    prepared: &PreparedDeviceChange,
    signed: &SignedAdministrativeRequest,
) -> Result<()> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    if !hosted.is_active().await {
        return Err(DocumentAcpError::NotActive);
    }
    if account_of(data)? != prepared.account {
        return Err(DocumentAcpError::DeviceApprovalMismatch);
    }
    apply_change(hosted, prepared, signed)
        .await
        .map_err(|unsettled| unsettled.error)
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
                tokio::time::sleep(device_sync::retry_delay(attempt)).await;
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
    let Some(prepared) = prepare_change(hosted, account, change.clone()).await? else {
        return Ok(());
    };
    let signed = sign_device_change(
        owner,
        account,
        hosted.genesis_id(),
        &change,
        prepared.request(),
    )
    .await?;
    apply_change(hosted, &prepared, &signed).await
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
/// device with transport key `key` (lowercase hexadecimal) from Vera and
/// revoke its transport grants. The stored entry is kept until both settle
/// so the account can retry with the same key after an interruption.
pub async fn remove_device(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let (data, node, owner, key) = (data.to_owned(), node.clone(), owner.clone(), key.to_owned());
    tokio::spawn(async move {
        let changes = membership_changes(&node);
        let _changing = changes.0.lock().await;
        revoke(&data, &node, &owner, &key).await
    })
    .await
    .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?
}

async fn revoke(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let removed = embedded_vera::device_key(key)?;
    let grants = match DeviceList::of(data)
        .read()?
        .into_iter()
        .find(|device| device.key == key)
    {
        Some(device) => {
            let account = account_of(data)?;
            let scope = recorded_deployment(data)?
                .and_then(|deployment| deployment.transport)
                .filter(|scope| scope.account == account)
                .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
            let did =
                identity::Did::new(&device.node).map_err(|_| DocumentAcpError::DevicesDamaged)?;
            Some((scope, did, device.node_document))
        }
        None => None,
    };
    change_device(data, node, owner, DeviceChange::Remove(removed)).await?;
    if let Some((scope, did, document)) = grants {
        let result = match document {
            Some(document) => {
                let signer = owner
                    .client_signer()
                    .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
                crate::config_client::transport_sentinel::revoke_device_grants(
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
