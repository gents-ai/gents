use gents_protocol::owed_settlement::OwedStanding;

use super::{
    close_owed_in_txn, document_deleted, keep_runtime_owned, load_enrollment_grant_receipts,
    owes_tuple, principal, surviving_permissions, withdrawal_owed, EnrollmentGrantError,
    EnrollmentGrantReceipt, EnrollmentGrantTuple,
};
use crate::config_client::{ConfigAccess, ConfigClientError};

/// Lean `Identity.EnrollmentGrant.SettlementStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SettlementStep {
    Issue,
    Close,
    Leave,
}

/// Lean `Identity.EnrollmentGrant.settlementStep`.
pub fn settlement_step(owed: bool, taken_over: bool) -> SettlementStep {
    match (owed, taken_over) {
        (true, true) => SettlementStep::Close,
        (true, false) => SettlementStep::Issue,
        (false, _) => SettlementStep::Leave,
    }
}

/// Lean `Identity.EnrollmentGrant.AfterRemoval`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AfterRemoval {
    Reissue,
    Close,
}

/// Lean `Identity.EnrollmentGrant.afterRemoval`.
pub fn after_removal(taken_over: bool) -> AfterRemoval {
    match taken_over {
        true => AfterRemoval::Reissue,
        false => AfterRemoval::Close,
    }
}

/// One member's receipts as the settlement decides from them.
pub(super) struct Owing {
    member: identity::Did,
    receipts: Vec<EnrollmentGrantReceipt>,
}

impl Owing {
    pub(super) async fn load(
        runtime: &ConfigAccess,
        member: &str,
    ) -> Result<Self, EnrollmentGrantError> {
        Ok(Self {
            member: identity::Did::new(member).map_err(EnrollmentGrantError::MemberIdentity)?,
            receipts: load_enrollment_grant_receipts(runtime, member).await?,
        })
    }

    fn ids(&self, flagged: fn(&EnrollmentGrantReceipt) -> bool) -> Vec<String> {
        self.receipts
            .iter()
            .filter(|receipt| flagged(receipt))
            .map(|receipt| receipt.doc_id.clone())
            .collect()
    }

    fn relations(&self, flagged: fn(&EnrollmentGrantReceipt) -> bool) -> Vec<EnrollmentGrantTuple> {
        let mut relations = Vec::new();
        for tuple in self
            .receipts
            .iter()
            .filter(|receipt| flagged(receipt))
            .flat_map(|receipt| &receipt.tuples)
            .filter(|tuple| tuple.is_relation())
        {
            if !relations.contains(tuple) {
                relations.push(tuple.clone());
            }
        }
        relations
    }

    fn accounted(&self, tuple: &EnrollmentGrantTuple) -> bool {
        self.receipts
            .iter()
            .any(|receipt| receipt.accounts(self.member.as_str(), tuple))
    }

    fn owes(&self, tuple: &EnrollmentGrantTuple) -> bool {
        owes_tuple(self.member.as_str(), tuple, &self.receipts)
    }
}

/// Every member some receipt still owes a relation's removal for, and, with
/// `restorations`, every member owed a relation's restoration, as the
/// runtime reads them.
async fn owed_members(
    runtime: &ConfigAccess,
    restorations: bool,
) -> Result<Vec<String>, EnrollmentGrantError> {
    use gents_protocol::document_query::{
        fields::network_enrollment_grant as fields, Filter, Query, Selection,
    };
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::MEMBER_DID)
            .field(fields::REQUESTED)
            .field(fields::TUPLES)
            .field(fields::WITHDRAWN_AT)
            .field(fields::WITHDRAWAL_OWED_AT)
            .field(fields::RESTORATION_OWED_AT),
    )
    .filter(match restorations {
        true => Filter::any([
            Filter::not_null(fields::WITHDRAWAL_OWED_AT),
            Filter::not_null(fields::RESTORATION_OWED_AT),
        ]),
        false => Filter::not_null(fields::WITHDRAWAL_OWED_AT),
    })
    .render();
    let response = runtime
        .read_for_decision(&rendered)
        .await
        .map_err(EnrollmentGrantError::Read)?;
    let mut members: Vec<String> = keep_runtime_owned(runtime, &principal(runtime)?, &response)
        .await?
        .into_iter()
        .map(|receipt| receipt.member_did)
        .collect();
    members.sort();
    members.dedup();
    Ok(members)
}

/// Atomically close `owed` removal receipts and, when `mark_surviving` is
/// non-empty, mark those surviving live receipts with `restoration_owed_at` so
/// a crash or failure while re-issuing suspended node permissions is
/// deterministically retried on the next settlement pass.
pub(super) async fn close_and_mark_surviving_restoration(
    runtime: &ConfigAccess,
    owed: &[String],
    mark_surviving: &[String],
) -> Result<(), EnrollmentGrantError> {
    use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Input};
    if owed.is_empty() && mark_surviving.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    runtime
        .transact_write("enrollment_grant.close_owed", |txn| {
            let now = &now;
            Box::pin(async move {
                let owed: Vec<&str> = owed.iter().map(String::as_str).collect();
                close_owed_in_txn(txn, &owed).await?;
                for receipt in mark_surviving {
                    super::update_receipt_in_txn(
                        txn,
                        receipt,
                        Input::new().set(fields::RESTORATION_OWED_AT, now.as_str()),
                    )
                    .await?;
                }
                Ok(())
            })
        })
        .await
}

/// Live receipts of `member` that carry still-derived node permissions whose
/// re-issuance must be tracked across settlement close and crash recovery.
fn surviving_permission_receipt_ids(owing: &Owing) -> Vec<String> {
    owing
        .receipts
        .iter()
        .filter(|receipt| {
            !receipt.withdrawn
                && receipt.member_did == owing.member.as_str()
                && receipt.tuples.iter().any(|tuple| {
                    matches!(tuple, EnrollmentGrantTuple::Permission(_)) && tuple.derivable()
                })
        })
        .map(|receipt| receipt.doc_id.clone())
        .collect()
}

/// One relation of `member` as `caller` may observe it. Only an actor that
/// may manage the relation may observe it (Lean `observeAdministrator`), so a
/// caller refused the observation may not change the relation either, and its
/// withdrawal is not the caller's to settle.
enum Observed {
    Held,
    Absent,
    /// The document was deleted, and its relations with it.
    Deleted,
    NotTheCallers,
}

async fn observe_as(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    tuple: &EnrollmentGrantTuple,
) -> Result<Observed, ConfigClientError> {
    let Some(relation) = tuple.relation(node_doc_id) else {
        return Ok(Observed::Absent);
    };
    match caller
        .observe_actor_relationship(
            relation.collection,
            relation.doc_id,
            relation.relation,
            member,
        )
        .await
    {
        Ok(true) => Ok(Observed::Held),
        Ok(false) => Ok(Observed::Absent),
        Err(refused) if refused.is_permission_denied() => {
            if document_deleted(runtime, tuple).await? {
                Ok(Observed::Deleted)
            } else {
                Ok(Observed::NotTheCallers)
            }
        }
        Err(_) if document_deleted(runtime, tuple).await? => Ok(Observed::Deleted),
        Err(error) => Err(error),
    }
}

async fn add_as(
    caller: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    tuple: &EnrollmentGrantTuple,
) -> Result<(), ConfigClientError> {
    match tuple.relation(node_doc_id) {
        Some(relation) => {
            caller
                .add_enrollment_relationship(
                    relation.collection,
                    relation.doc_id,
                    relation.relation,
                    member,
                )
                .await
        }
        None => Ok(()),
    }
}

/// Whether the caller manages every relation the pass had to change.
pub(super) enum Pass {
    Done,
    NotTheCallers,
}

/// Lean `restoreBy`: observe each relation as `caller` and restore it unless
/// it is held, its removal is owed again or no live receipt accounts for it
/// (`restorationStep`). A runtime revocation can commit after this read. The
/// add leaves its removal owed (`tla/SettlementRevocation.tla`).
pub(super) async fn restore_as(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    owing: &Owing,
) -> Result<Pass, ConfigClientError> {
    for tuple in owing.relations(|receipt| receipt.withdrawn && receipt.restore) {
        let held = match observe_as(caller, runtime, node_doc_id, &owing.member, &tuple).await? {
            Observed::NotTheCallers => return Ok(Pass::NotTheCallers),
            Observed::Deleted => continue,
            Observed::Held => true,
            Observed::Absent => false,
        };
        if restoration_step(owing.owes(&tuple), held, owing.accounted(&tuple))
            == RestorationStep::Restore
        {
            add_as(caller, node_doc_id, &owing.member, &tuple).await?;
        }
    }
    Ok(Pass::Done)
}

async fn clear_restoration(
    runtime: &ConfigAccess,
    restoring: &[String],
) -> Result<(), EnrollmentGrantError> {
    use gents_protocol::document_query::{fields::network_enrollment_grant as fields, Input};
    runtime
        .transact_write("enrollment_grant.close_restoration", |txn| {
            Box::pin(async move {
                for receipt in restoring {
                    super::update_receipt_in_txn(
                        txn,
                        receipt,
                        Input::new().set_null(fields::RESTORATION_OWED_AT),
                    )
                    .await?;
                }
                Ok(())
            })
        })
        .await
}

/// Lean `Identity.EnrollmentGrant.RestorationStep`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestorationStep {
    Restore,
    Close,
}

/// Lean `Identity.EnrollmentGrant.restorationStep`.
pub fn restoration_step(owed: bool, held: bool, accounted_for: bool) -> RestorationStep {
    match owed || held || !accounted_for {
        true => RestorationStep::Close,
        false => RestorationStep::Restore,
    }
}

/// Remove `tuples` from `member` as `caller`; an absent relation needs no
/// removal.
async fn remove_as(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &identity::Did,
    tuples: &[EnrollmentGrantTuple],
) -> Result<Pass, ConfigClientError> {
    for tuple in tuples {
        match observe_as(caller, runtime, node_doc_id, member, tuple).await? {
            Observed::NotTheCallers => return Ok(Pass::NotTheCallers),
            Observed::Absent | Observed::Deleted => {}
            Observed::Held => {
                if let Some(relation) = tuple.relation(node_doc_id) {
                    caller
                        .delete_actor_relationship(
                            relation.collection,
                            relation.doc_id,
                            relation.relation,
                            member,
                        )
                        .await?;
                }
            }
        }
    }
    Ok(Pass::Done)
}

/// Issue, as `caller` and under the credential its access carries, every
/// relation withdrawal the home owes (Lean
/// `Identity.EnrollmentGrant.settle`, `settlementStep`, `afterRemoval`), and
/// report the standing of each the caller may issue. A withdrawal the caller
/// may not issue stays owed and is not reported: it is not the caller's to
/// settle. `runtime` reads and closes the receipts it owns.
pub async fn settle_owed_withdrawals(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
) -> Result<Vec<OwedStanding>, EnrollmentGrantError> {
    #[cfg(feature = "embedded-node")]
    if let Some(node) = runtime.local_node() {
        let caller = crate::identity::enrollment_gate::on_node(node, caller).await?;
        let node = node.clone();
        let (caller, runtime, node_doc_id) = (caller, runtime.clone(), node_doc_id.to_owned());
        return crate::identity::enrollment_gate::to_completion(
            async move {
                let _decision = crate::identity::lock_client_access_gate(&node).await;
                let mut standings = Vec::new();
                for member in owed_members(&runtime, true).await? {
                    standings
                        .extend(settle_member(&caller, &runtime, &node_doc_id, &member).await?);
                }
                Ok(standings)
            },
            EnrollmentGrantError::Interrupted,
        )
        .await;
    }
    #[cfg(not(feature = "embedded-node"))]
    let _ = (caller, runtime, node_doc_id);
    Err(EnrollmentGrantError::SettlementRequiresLocal)
}

/// Restore any owed restorations for `member` (Lean `restoreBy`) and retry any
/// surviving live receipts whose suspended node permissions were not yet
/// re-issued after settlement closed their owed removal debt. Returns `None`
/// when `caller` may not manage one of the relations (`Pass::NotTheCallers`).
pub(super) async fn restore_member(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &str,
) -> Result<Option<Option<OwedStanding>>, EnrollmentGrantError> {
    let before = Owing::load(runtime, member).await?;
    let mut standing: Option<OwedStanding> = None;
    let restoring_relations = before.ids(|receipt| receipt.withdrawn && receipt.restore);
    if !restoring_relations.is_empty() {
        match restore_as(caller, runtime, node_doc_id, &before).await {
            Ok(Pass::Done) => {
                clear_restoration(runtime, &restoring_relations).await?;
                standing = Some(OwedStanding::Settled);
            }
            Ok(Pass::NotTheCallers) => return Ok(None),
            Err(error) => {
                tracing::warn!(%error, member, "an owed relation restoration was not issued");
                standing = Some(OwedStanding::Sending);
            }
        }
    }
    let restoring_permissions = before.ids(|receipt| !receipt.withdrawn && receipt.restore);
    if !restoring_permissions.is_empty()
        && !withdrawal_owed(before.member.as_str(), &before.receipts)
    {
        match restore_surviving_permissions(runtime, &before).await {
            Ok(()) => {
                clear_restoration(runtime, &restoring_permissions).await?;
                if standing.is_none() {
                    standing = Some(OwedStanding::Settled);
                }
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    member,
                    "surviving participant permissions were not restored on retry"
                );
                standing = Some(OwedStanding::Sending);
            }
        }
    }
    Ok(Some(standing))
}

/// Settle owed relation removals for `member` (Lean `settle`) and re-issue any
/// surviving live receipts' suspended node permissions once all owed removals
/// for `member` are closed. Persists `restoration_owed_at` on surviving live
/// receipts atomically with closing `owed`, clearing it only after permission
/// restoration succeeds so crashes or transient failures are retried.
pub(super) async fn settle_owed_only(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &str,
) -> Result<Vec<OwedStanding>, EnrollmentGrantError> {
    let mut standings = Vec::new();
    let before = Owing::load(runtime, member).await?;
    let owed = before.ids(|receipt| receipt.owed);
    let mark_surviving = if owed.is_empty() {
        Vec::new()
    } else {
        surviving_permission_receipt_ids(&before)
    };
    let due: Vec<_> = before
        .relations(|receipt| receipt.owed)
        .into_iter()
        .filter(|tuple| settlement_step(true, before.accounted(tuple)) == SettlementStep::Issue)
        .collect();
    if due.is_empty() {
        close_and_mark_surviving_restoration(runtime, &owed, &mark_surviving).await?;
        if !owed.is_empty() {
            let after = Owing::load(runtime, member).await?;
            match restore_surviving_permissions(runtime, &after).await {
                Ok(()) => {
                    if !mark_surviving.is_empty() {
                        clear_restoration(runtime, &mark_surviving).await?;
                    }
                }
                Err(error) => {
                    tracing::warn!(%error, member, "surviving participant permissions were not restored after settlement");
                    standings.push(OwedStanding::Sending);
                }
            }
        }
        return Ok(standings);
    }
    match remove_as(caller, runtime, node_doc_id, &before.member, &due).await {
        Ok(Pass::Done) => {}
        Ok(Pass::NotTheCallers) => return Ok(standings),
        Err(error) => {
            tracing::warn!(%error, member, "an owed relation withdrawal was not issued");
            standings.push(OwedStanding::Sending);
            return Ok(standings);
        }
    }
    close_and_mark_surviving_restoration(runtime, &owed, &mark_surviving).await?;
    let after = Owing::load(runtime, member).await?;
    let mut standing = OwedStanding::Settled;
    for tuple in &due {
        if after_removal(after.accounted(tuple)) == AfterRemoval::Close {
            continue;
        }
        if let Err(error) = add_as(caller, node_doc_id, &after.member, tuple).await {
            tracing::warn!(%error, member, "a relation an approval took over stays owed its restoration");
            standing = OwedStanding::Sending;
        }
    }
    match restore_surviving_permissions(runtime, &after).await {
        Ok(()) => {
            if !mark_surviving.is_empty() {
                clear_restoration(runtime, &mark_surviving).await?;
            }
        }
        Err(error) => {
            tracing::warn!(%error, member, "surviving participant permissions were not restored after settlement");
            standing = OwedStanding::Sending;
        }
    }
    standings.push(standing);
    Ok(standings)
}

/// [`settle_owed_withdrawals`] of one member.
pub(super) async fn settle_member(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
    member: &str,
) -> Result<Vec<OwedStanding>, EnrollmentGrantError> {
    let mut standings = Vec::new();
    match restore_member(caller, runtime, node_doc_id, member).await? {
        None => return Ok(standings),
        Some(Some(standing)) => standings.push(standing),
        Some(None) => {}
    }
    standings.extend(settle_owed_only(caller, runtime, node_doc_id, member).await?);
    Ok(standings)
}

/// Re-issue suspended node permissions accounted for by surviving live
/// receipts once settlement has cleared every owed removal for `after.member`
/// (Lean `Identity.EnrollmentGrant.settle`,
/// `settle_restores_surviving_permissions`).
async fn restore_surviving_permissions(
    runtime: &ConfigAccess,
    after: &Owing,
) -> Result<(), ConfigClientError> {
    if withdrawal_owed(after.member.as_str(), &after.receipts) {
        return Ok(());
    }
    for permission in surviving_permissions(after.member.as_str(), &after.receipts) {
        runtime
            .grant_node_permission(&after.member, permission)
            .await?;
    }
    Ok(())
}

/// Lean `permissionGrantAdmitted`.
pub fn permission_grant_admitted(owed: bool) -> bool {
    !owed
}

/// The runtime principal's access to `node`, when `node` serves a runtime
/// that keeps enrollment grant receipts.
#[cfg(feature = "embedded-node")]
fn receipt_reader(node: &std::sync::Arc<defra_node::Node>) -> Option<ConfigAccess> {
    let runtime = identity::Did::new(node.node_identity_did()?).ok()?;
    node.get_collection(super::RECEIPT_COLLECTION)
        .ok()
        .flatten()?;
    Some(ConfigAccess::local_as(node.clone(), runtime))
}

/// The receipts on `node` that owe the removal of a relation of `member`
/// (Lean `owedFor`), as the runtime reads them.
#[cfg(feature = "embedded-node")]
pub(crate) async fn owed_removal_receipts(
    node: &std::sync::Arc<defra_node::Node>,
    member: &str,
) -> Result<Vec<String>, ConfigClientError> {
    removal_receipts(node, member, None).await
}

#[cfg(feature = "embedded-node")]
async fn removal_receipts(
    node: &std::sync::Arc<defra_node::Node>,
    member: &str,
    document: Option<&str>,
) -> Result<Vec<String>, ConfigClientError> {
    use gents_protocol::document_query::{
        fields::network_enrollment_grant as fields, Filter, Query, Selection,
    };
    let Some(runtime) = receipt_reader(node) else {
        return Ok(Vec::new());
    };
    let Ok(node_runtime) = principal(&runtime) else {
        return Ok(Vec::new());
    };
    let mut filter =
        Filter::eq(fields::MEMBER_DID, member).and(Filter::not_null(fields::WITHDRAWAL_OWED_AT));
    if let Some(doc) = document {
        filter = filter.and(Filter::eq(fields::NODE_DOC_ID, doc));
    }
    let rendered = Query::select(Selection::doc_id().field(fields::TUPLES))
        .filter(filter)
        .render();
    let response = runtime.read_for_decision(&rendered).await?;
    let ids =
        gents_protocol::graphql::graphql_rows_from_response(&response, super::RECEIPT_COLLECTION)
            .iter()
            .filter(|row| {
                document.is_none()
                    || row["tuples"].as_array().is_some_and(|tuples| {
                        tuples
                            .iter()
                            .any(|tuple| tuple == super::NODE_ADMINISTRATOR)
                    })
            })
            .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
            .collect();
    super::runtime_owned_ids(&runtime, &node_runtime, super::RECEIPT_COLLECTION, ids).await
}

/// Close `member`'s owed removal on `node` after a deliberate grant of the
/// relation (Lean `grantOther`, `clearOwed`).
#[cfg(feature = "embedded-node")]
pub(crate) async fn close_owed_removal(
    node: &std::sync::Arc<defra_node::Node>,
    doc: &str,
    member: &str,
) -> Result<(), ConfigClientError> {
    let owed = removal_receipts(node, member, Some(doc)).await?;
    let Some(runtime) = receipt_reader(node) else {
        return Ok(());
    };
    if owed.is_empty() {
        return Ok(());
    }
    runtime
        .transact_write("enrollment_grant.close_granted", |txn| {
            let owed = &owed;
            Box::pin(async move {
                let owed: Vec<&str> = owed.iter().map(String::as_str).collect();
                super::close_owed_in_txn(txn, &owed).await
            })
        })
        .await
        .map_err(|error| match error {
            EnrollmentGrantError::Retire(error) => error,
            _ => ConfigClientError::OwedRemovalUnconfirmed,
        })
}

/// Lean `lapseClock`: the provider's time where there is one, bounded below by
/// the node's wall clock, in Unix seconds.
pub fn lapse_clock(provider: Option<u64>, wall: u64) -> u64 {
    provider.unwrap_or(0).max(wall)
}

/// Lean `membershipLapsed`: every current authorization lease of the member,
/// in Unix seconds, has ended on the lapse clock.
pub fn membership_lapsed(provider: Option<u64>, wall: u64, leases: &[u64]) -> bool {
    let now = lapse_clock(provider, wall);
    !leases.is_empty() && leases.iter().all(|expires| *expires <= now)
}

/// The relation removals the home owes that `caller` may complete:
/// those whose relations it may observe, which only a manager of a relation
/// may (Lean `observeAdministrator`).
pub async fn owed_removals(
    caller: &ConfigAccess,
    runtime: &ConfigAccess,
    node_doc_id: &str,
) -> Result<Vec<gents_protocol::owed_settlement::OwedRemoval>, EnrollmentGrantError> {
    let mut removals = Vec::new();
    'members: for member in owed_members(runtime, false).await? {
        let owing = Owing::load(runtime, &member).await?;
        let mut relation_held = false;
        for tuple in owing.relations(|receipt| receipt.owed) {
            match observe_as(caller, runtime, node_doc_id, &owing.member, &tuple)
                .await
                .map_err(EnrollmentGrantError::Observe)?
            {
                Observed::NotTheCallers => continue 'members,
                Observed::Held => relation_held |= !owing.accounted(&tuple),
                Observed::Absent | Observed::Deleted => {}
            }
        }
        removals.push(gents_protocol::owed_settlement::OwedRemoval {
            member_did: member,
            relation_held,
        });
    }
    Ok(removals)
}
