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
use gents_store::local::document_acp::administration::{self, AdministerNext};
use gents_store::local::document_acp::{
    embedded_vera, recorded_deployment, update_deployment, DocumentAcpError, HomeDevice,
    PairingGrant, PendingPairingGrant, VeraConnection,
};
use nuclei::sync::Mutex;
use serde::{Deserialize, Serialize};
use vera_embedded::{
    AdministrativeCommand, DeviceChange, DeviceSet, OperatorApproval, PublicKey,
    SignedAdministrativeRequest,
};

use super::switch::run_blocking_record;
use super::{device_sync, Result};

/// How long an administrative request the account signs stays valid: the
/// bound on sending it again.
pub(super) const REQUEST_LIFETIME: Duration = Duration::from_secs(600);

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

pub(super) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The account's approval of `signed`'s request, by the account's own
/// client `owner`: the account is the deployment's only operator.
pub(super) async fn approved(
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

pub(crate) async fn administer(
    hosted: &defra_node::EmbeddedVeraNode,
    signed: &SignedAdministrativeRequest,
) -> std::result::Result<(), Unsettled> {
    use administration::AdministerError;
    administration::administer(hosted, signed)
        .await
        .map_err(|error| match error {
            AdministerError::Refused(source) => Unsettled {
                next: AdministerNext::Withdraw,
                error: DocumentAcpError::DevicesNotChanged(Box::new(source)),
            },
            AdministerError::Stopped(_) => DocumentAcpError::HomeStopped.into(),
            AdministerError::Unconfirmed(_) => DocumentAcpError::DevicesChangeUnconfirmed.into(),
        })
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
    let Some(signed) = prepared_change(node, owner, account, change).await? else {
        return Ok(());
    };
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    administer(hosted, &signed).await
}

async fn prepared_change(
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    change: DeviceChange,
) -> std::result::Result<Option<SignedAdministrativeRequest>, Unsettled> {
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
                return Ok(None);
            }
            if !super::devices::can_admit_device(state.listed().count(), false) {
                return Err(DocumentAcpError::TooManyDevices.into());
            }
        }
        DeviceChange::Remove(_) => {
            if let Ok(state) = hosted.devices().await {
                if shows(&state, &change)? {
                    return Ok(None);
                }
            }
        }
    }
    let request = hosted
        .device_request(change, now() + REQUEST_LIFETIME.as_secs())
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    Ok(Some(approved(owner, account, request).await?))
}

/// Record the exact Add before it can reach Vera. Recovery can resend the
/// same signed request for a finalized answer even when no key is listed yet.
pub(super) async fn add_paired_device(
    data: &Path,
    node: &defra_node::Node,
    owner: &ConfigAccess,
    account: &identity::Did,
    key: PublicKey,
) -> std::result::Result<(), Unsettled> {
    let Some(signed) = prepared_change(node, owner, account, DeviceChange::Add(key)).await? else {
        return Ok(());
    };
    let encoded = serde_json::to_value(&signed).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    run_blocking_record(data, move |data| {
        update_deployment(data, |deployment| {
            if deployment.pending_device_add.is_some() {
                return Err(DocumentAcpError::DevicesChangeUnconfirmed);
            }
            deployment.pending_device_add = Some(encoded);
            Ok(Some(()))
        })?;
        Ok(())
    })
    .await?;
    settle_pending_add(data, node, &signed).await
}

async fn settle_pending_add(
    data: &Path,
    node: &defra_node::Node,
    signed: &SignedAdministrativeRequest,
) -> std::result::Result<(), Unsettled> {
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let outcome = administer(hosted, signed).await;
    if outcome.is_ok() {
        let AdministrativeCommand::AddDevice(key) = &signed.request.command else {
            return Err(DocumentAcpError::DevicesDamaged.into());
        };
        let state = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        if record_of(Some(&state), key) != StateRecord::Listed {
            return Err(DocumentAcpError::DevicesChangeUnconfirmed.into());
        }
    }
    if matches!(
        &outcome,
        Ok(())
            | Err(Unsettled {
                next: AdministerNext::Withdraw,
                ..
            })
    ) {
        run_blocking_record(data, |data| {
            update_deployment(data, |deployment| {
                deployment.pending_device_add = None;
                Ok(Some(()))
            })?;
            Ok(())
        })
        .await?;
    }
    outcome
}

async fn recover_pending_add(data: &Path, node: &defra_node::Node, key: &[u8; 32]) -> Result<()> {
    let pending = run_blocking_record(data, recorded_deployment)
        .await?
        .and_then(|deployment| deployment.pending_device_add);
    let Some(pending) = pending else {
        return Ok(());
    };
    let signed: SignedAdministrativeRequest =
        serde_json::from_value(pending).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    let AdministrativeCommand::AddDevice(pending_key) = &signed.request.command else {
        return Err(DocumentAcpError::DevicesDamaged);
    };
    if pending_key != key {
        return Ok(());
    }
    match settle_pending_add(data, node, &signed).await {
        Ok(()) => Ok(()),
        Err(unsettled) if unsettled.next == AdministerNext::Withdraw => Ok(()),
        Err(unsettled) => Err(unsettled.error),
    }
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
    self::change(
        node,
        owner,
        &run_blocking_record(data, account_of).await?,
        change,
    )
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
/// Every device votes under a key its own node created and never sent
/// elsewhere, so removing a device revokes its voting authority in Vera
/// state and its DefraDB transport grants; no other device holds a key it
/// could still sign for the home with.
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

async fn record_pairing_grant(data: &Path, grant: PendingPairingGrant) -> Result<()> {
    run_blocking_record(data, move |data| {
        update_deployment(data, |deployment| {
            if deployment
                .pending_pairing_grants
                .iter()
                .any(|pending| pending.key == grant.key)
            {
                return Err(DocumentAcpError::PairingGrantOwnershipUnknown);
            }
            deployment.pending_pairing_grants.push(grant);
            Ok(Some(()))
        })?;
        Ok(())
    })
    .await
}

async fn pending_pairing_grant(data: &Path, key: &str) -> Result<Option<PendingPairingGrant>> {
    Ok(run_blocking_record(data, recorded_deployment)
        .await?
        .and_then(|deployment| {
            deployment
                .pending_pairing_grants
                .into_iter()
                .find(|grant| grant.key == key)
        }))
}

pub(super) async fn clear_pairing_grant(data: &Path, key: &str) -> Result<()> {
    let key = key.to_owned();
    run_blocking_record(data, move |data| {
        update_deployment(data, |deployment| {
            let before = deployment.pending_pairing_grants.len();
            deployment
                .pending_pairing_grants
                .retain(|grant| grant.key != key);
            Ok((before != deployment.pending_pairing_grants.len()).then_some(()))
        })?;
        Ok(())
    })
    .await
}

/// `DeviceList.GrantCleanup`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum GrantCleanup {
    Finish,
    Revoke,
    Retain,
}

/// `DeviceList.settleInterruptedGrant`.
fn settle_interrupted_grant(grant: PairingGrant) -> GrantCleanup {
    match grant {
        PairingGrant::Absent | PairingGrant::Held => GrantCleanup::Finish,
        PairingGrant::Granted => GrantCleanup::Revoke,
        PairingGrant::Attempted => GrantCleanup::Retain,
    }
}

/// Journal the grant this pairing is about to write, with whether `candidate`
/// already holds it, then write it and journal that it was written.
pub(super) async fn grant_pairing_membership(
    data: &Path,
    owner: &ConfigAccess,
    key: &str,
    candidate: &identity::Did,
    group: &str,
) -> Result<String> {
    let held = owner
        .holds_shared_device_membership(group, candidate)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    record_pairing_grant(
        data,
        PendingPairingGrant {
            operation: rand::random(),
            key: key.to_owned(),
            candidate: candidate.clone(),
            group: group.to_owned(),
            standing: if held == Some(true) {
                PairingGrant::Held
            } else {
                PairingGrant::Attempted
            },
        },
    )
    .await?;
    let document = owner
        .set_shared_device_membership(group, candidate, true)
        .await
        .map_err(|source| DocumentAcpError::NotPaired(Box::new(source)))?;
    if held == Some(false) {
        confirm_pairing_grant(data, key).await?;
    }
    Ok(document)
}

async fn confirm_pairing_grant(data: &Path, key: &str) -> Result<()> {
    let key = key.to_owned();
    run_blocking_record(data, move |data| {
        update_deployment(data, |deployment| {
            let grant = deployment
                .pending_pairing_grants
                .iter_mut()
                .find(|grant| grant.key == key)
                .ok_or(DocumentAcpError::DevicesDamaged)?;
            grant.standing = PairingGrant::Granted;
            Ok(Some(()))
        })?;
        Ok(())
    })
    .await
}

/// Once the interrupted pairing's Vera key is gone, settle the grant its
/// journal records.
pub(super) async fn settle_pairing_grant(
    data: &Path,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let grant = pending_pairing_grant(data, key).await?;
    let standing = grant
        .as_ref()
        .map_or(PairingGrant::Absent, |grant| grant.standing);
    match (settle_interrupted_grant(standing), grant) {
        (GrantCleanup::Finish, _) => clear_pairing_grant(data, key).await,
        (GrantCleanup::Revoke, Some(grant)) => {
            revoke_attempted_grant(data, owner, &grant.group, &grant).await
        }
        (GrantCleanup::Revoke | GrantCleanup::Retain, _) => {
            Err(DocumentAcpError::PairingGrantOwnershipUnknown)
        }
    }
}

/// `DeviceList.withdrawInterruptedPairing`.
fn withdraw_interrupted_pairing(voter_certified: bool) -> bool {
    !voter_certified
}

/// Withdraw a pending pairing unless its joining device has already reached
/// certified voter enrollment. Callers must have established that the
/// candidate was not a member before beginning this pairing.
pub async fn withdraw_unenrolled_device(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    account: &identity::Did,
    candidate: &identity::Did,
    expected_key: &str,
) -> Result<()> {
    let changes = membership_changes(node);
    let _changing = changes.0.lock().await;
    if &run_blocking_record(data, account_of).await? != account || !owner.signs_as_account(account)
    {
        return Err(DocumentAcpError::PairingOtherAccount);
    }
    let grant = pending_pairing_grant(data, expected_key).await?;
    if grant
        .as_ref()
        .is_some_and(|grant| &grant.candidate != candidate)
    {
        return Err(DocumentAcpError::PairingMismatch);
    }
    let listed = device_sync::read_devices(data)
        .await?
        .into_iter()
        .find(|device| device.node == candidate.as_str());
    if listed
        .as_ref()
        .is_some_and(|device| device.key != expected_key)
    {
        // The candidate's current membership belongs to its later key.
        return match grant.map(|grant| settle_interrupted_grant(grant.standing)) {
            None | Some(GrantCleanup::Finish) => clear_pairing_grant(data, expected_key).await,
            Some(GrantCleanup::Revoke | GrantCleanup::Retain) => {
                Err(DocumentAcpError::PairingGrantOwnershipUnknown)
            }
        };
    }
    let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
    let key = embedded_vera::device_key(expected_key)?;
    let raw = key_bytes(&key)?;
    recover_pending_add(data, node, &raw).await?;
    let state = hosted
        .devices()
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
    let record = record_of(Some(&state), &raw);
    if listed.is_none() && record != StateRecord::Listed && grant.is_none() {
        // A pending journal alone, or a previously removed key, cannot
        // identify a current ACP grant.
        return Ok(());
    }

    // Capture the finalized administrative sequence before checking the voter.
    // An enrollment that finalizes after the check takes this sequence first;
    // resending this removal cannot then remove the newly certified device.
    let removal = if record == StateRecord::Listed {
        Some(
            hosted
                .device_request(
                    DeviceChange::Remove(key),
                    now() + REQUEST_LIFETIME.as_secs(),
                )
                .await
                .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?,
        )
    } else {
        None
    };
    let certified = hosted
        .device_voter(&raw)
        .await
        .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?
        .is_some();
    if !withdraw_interrupted_pairing(certified) {
        return clear_pairing_grant(data, expected_key).await;
    }
    if let Some(request) = removal {
        let signed = approved(owner, account, request).await?;
        if let Err(unsettled) = administer(hosted, &signed).await {
            if matches!(hosted.device_voter(&raw).await, Ok(Some(_))) {
                return clear_pairing_grant(data, expected_key).await;
            }
            return Err(unsettled.error);
        }
    }
    settle_pairing_grant(data, owner, expected_key).await?;
    if let Some(device) = listed {
        for replaced in &device.replaced {
            if replaced != expected_key {
                change_device(
                    data,
                    node,
                    owner,
                    DeviceChange::Remove(embedded_vera::device_key(replaced)?),
                )
                .await?;
            }
        }
        withdraw_address(data, node, expected_key).await?;
    }
    Ok(())
}

pub(super) async fn remove_membership_if_present(
    owner: &ConfigAccess,
    group: &str,
    candidate: &identity::Did,
) -> Result<()> {
    if owner
        .observe_actor_relationship("AccountDeviceGroup", group, "member", candidate)
        .await
        .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?
    {
        owner
            .set_shared_device_membership(group, candidate, false)
            .await
            .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
    }
    Ok(())
}

async fn revoke(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    key: &str,
) -> Result<()> {
    let account = run_blocking_record(data, account_of).await?;
    if !owner.signs_as_account(&account) {
        return Err(DocumentAcpError::AccountKeyElsewhere);
    }
    let removed = embedded_vera::device_key(key)?;
    recover_pending_add(data, node, &key_bytes(&removed)?).await?;
    let listed_entry = device_sync::read_devices(data)
        .await?
        .into_iter()
        .find(|device| device.key == key);
    let Some(device) = listed_entry else {
        let hosted = node.embedded_vera().ok_or(DocumentAcpError::Unavailable)?;
        let in_vera = hosted
            .devices()
            .await
            .map_err(|source| DocumentAcpError::DevicesNotChanged(Box::new(source)))?;
        let raw = key_bytes(&removed)?;
        if let Some(grant) = pending_pairing_grant(data, key).await? {
            let scope = run_blocking_record(data, recorded_deployment)
                .await?
                .and_then(|deployment| deployment.transport)
                .filter(|scope| scope.account == account && scope.group == grant.group)
                .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
            if in_vera.listed().any(|listed| listed == raw) {
                change_device(data, node, owner, DeviceChange::Remove(removed)).await?;
            }
            revoke_attempted_grant(data, owner, &scope.group, &grant).await?;
            return Ok(());
        }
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
    revoke_grants_and_address(data, node, owner, device, keys_to_remove).await
}

async fn revoke_grants_and_address(
    data: &Path,
    node: &Arc<defra_node::Node>,
    owner: &ConfigAccess,
    device: HomeDevice,
    keys_to_remove: Vec<PublicKey>,
) -> Result<()> {
    let account = run_blocking_record(data, account_of).await?;
    let scope = run_blocking_record(data, recorded_deployment)
        .await?
        .and_then(|deployment| deployment.transport)
        .filter(|scope| scope.account == account)
        .ok_or(DocumentAcpError::TransportGrantsAwaitProvider)?;
    if device.node.is_empty() {
        return Err(DocumentAcpError::DevicesDamaged);
    }
    let did = identity::Did::new(&device.node).map_err(|_| DocumentAcpError::DevicesDamaged)?;
    for target_key in keys_to_remove {
        change_device(data, node, owner, DeviceChange::Remove(target_key)).await?;
    }
    if let Some(grant) = pending_pairing_grant(data, &device.key).await? {
        if grant.candidate != did || grant.group != scope.group {
            return Err(DocumentAcpError::PairingMismatch);
        }
        revoke_attempted_grant(data, owner, &scope.group, &grant).await?;
    } else {
        match device.node_document {
            Some(document) => {
                let signer = owner
                    .client_signer()
                    .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
                gents_store::config_client::transport_sentinel::revoke_device_grants(
                    node, &scope, &document, &did, &signer,
                )
                .await
                .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
            }
            None => remove_membership_if_present(owner, &scope.group, &did).await?,
        }
    }
    if !device.replaced.is_empty() {
        let replaced = device.replaced;
        run_blocking_record(data, move |data| {
            update_deployment(data, |deployment| {
                let grants = &mut deployment.pending_pairing_grants;
                let before = grants.len();
                grants.retain(|grant| {
                    grant.candidate != did
                        || grant.group != scope.group
                        || !replaced.contains(&grant.key)
                });
                Ok((before != grants.len()).then_some(()))
            })?;
            Ok(())
        })
        .await?;
    }
    withdraw_address(data, node, &device.key).await
}

async fn revoke_attempted_grant(
    data: &Path,
    owner: &ConfigAccess,
    group: &str,
    grant: &PendingPairingGrant,
) -> Result<()> {
    let document = owner
        .revoke_pairing_membership(group, &grant.candidate)
        .await
        .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?;
    let membership = std::iter::once(("AccountDeviceGroup", group, "member"));
    let node_grants = document.as_deref().into_iter().flat_map(|id| {
        [
            ("Node", id, "transport_publisher"),
            ("Node", id, "runtime_reader"),
        ]
    });
    for (collection, id, relation) in membership.chain(node_grants) {
        if owner
            .observe_actor_relationship(collection, id, relation, &grant.candidate)
            .await
            .map_err(|source| DocumentAcpError::DeviceGrantsNotRevoked(Box::new(source)))?
        {
            return Err(DocumentAcpError::DevicesChangeUnconfirmed);
        }
    }
    clear_pairing_grant(data, &grant.key).await
}

async fn withdraw_address(data: &Path, node: &Arc<defra_node::Node>, key: &str) -> Result<()> {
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
    let stored = device_sync::read_devices(data).await?;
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
