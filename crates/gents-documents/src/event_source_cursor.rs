use anyhow::{Context, Result};
use gents_protocol::event_delivery::EventConsumer;
use gents_protocol::trigger_delivery::EventSourceCursor;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::escape_graphql_string;
use serde::{Deserialize, Serialize};
use serde_json::json;

/// Lean `EventDelivery.ReadAccess.SourceProbeOutcome`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceProbeOutcome {
    Matched,
    FilterMiss,
    Unreadable,
}

/// Lean `EventDelivery.ReadAccess.ProbeAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeAction {
    Deliver,
    SettleFilterMiss,
    DeferUnreadable,
}

/// Lean `EventDelivery.ReadAccess.classifyProbe`.
pub fn classify_probe(
    policy_protected: bool,
    has_filter: bool,
    visible: bool,
    matched: bool,
) -> SourceProbeOutcome {
    if !visible {
        if policy_protected {
            SourceProbeOutcome::Unreadable
        } else {
            SourceProbeOutcome::FilterMiss
        }
    } else if !has_filter {
        if matched {
            SourceProbeOutcome::Matched
        } else if policy_protected {
            SourceProbeOutcome::Unreadable
        } else {
            SourceProbeOutcome::FilterMiss
        }
    } else if matched {
        SourceProbeOutcome::Matched
    } else {
        SourceProbeOutcome::FilterMiss
    }
}

/// Lean `EventDelivery.ReadAccess.probeAction`.
pub fn probe_action(outcome: SourceProbeOutcome) -> ProbeAction {
    match outcome {
        SourceProbeOutcome::Matched => ProbeAction::Deliver,
        SourceProbeOutcome::FilterMiss => ProbeAction::SettleFilterMiss,
        SourceProbeOutcome::Unreadable => ProbeAction::DeferUnreadable,
    }
}

/// Lean `EventDelivery.ReadAccess.cursorMayAdvance`.
pub fn cursor_may_advance(all_visible: bool, outcome: SourceProbeOutcome, admitted: bool) -> bool {
    if !all_visible {
        false
    } else {
        match outcome {
            SourceProbeOutcome::Unreadable => false,
            SourceProbeOutcome::FilterMiss => true,
            SourceProbeOutcome::Matched => admitted,
        }
    }
}

/// Lean `EventDelivery.TenantProbe.ProbeMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeMode {
    BoundedAtAuthRev,
    LegacyDeferUnreadable,
}

/// Lean `Conformance.MultiTenantProbe.ProbeOutcomeKind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProbeOutcomeKind {
    VisibleMatch,
    VisibleMiss,
    NotVisibleToActor,
    TransientError,
}

impl ProbeOutcomeKind {
    pub fn from_source_probe(outcome: SourceProbeOutcome) -> Self {
        match outcome {
            SourceProbeOutcome::Matched => Self::VisibleMatch,
            SourceProbeOutcome::FilterMiss => Self::VisibleMiss,
            SourceProbeOutcome::Unreadable => Self::NotVisibleToActor,
        }
    }
}

/// Lean `EventDelivery.TenantProbe.ActorProbeAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActorProbeAction {
    Deliver,
    SettleFilterMiss,
    SuppressAtCurrentAuthRev,
    DeferUnreadableSpin,
    RetryTransient,
    SkipTenantSuspended,
    SkipAlreadySeen,
    SkipSuppressedAtCurrentAuthRev,
}

/// Lean `EventDelivery.TenantProbe.decideActorProbe`:
/// pure finite-domain probe decision for one `(collection, trigger_id, actor_did, doc)`
/// checking BOTH `actor_tenant_active` and `source_tenant_active`, `already_seen`,
/// `suppressed_at_current_rev`, and `outcome`.
pub fn decide_actor_probe(
    mode: ProbeMode,
    actor_tenant_active: bool,
    source_tenant_active: bool,
    already_seen: bool,
    suppressed_at_current_rev: bool,
    outcome: ProbeOutcomeKind,
) -> ActorProbeAction {
    if !actor_tenant_active || !source_tenant_active {
        ActorProbeAction::SkipTenantSuspended
    } else if already_seen {
        ActorProbeAction::SkipAlreadySeen
    } else if suppressed_at_current_rev {
        ActorProbeAction::SkipSuppressedAtCurrentAuthRev
    } else {
        match outcome {
            ProbeOutcomeKind::VisibleMatch => ActorProbeAction::Deliver,
            ProbeOutcomeKind::VisibleMiss => ActorProbeAction::SettleFilterMiss,
            ProbeOutcomeKind::NotVisibleToActor => match mode {
                ProbeMode::BoundedAtAuthRev => ActorProbeAction::SuppressAtCurrentAuthRev,
                ProbeMode::LegacyDeferUnreadable => ActorProbeAction::DeferUnreadableSpin,
            },
            ProbeOutcomeKind::TransientError => ActorProbeAction::RetryTransient,
        }
    }
}

/// Lean `EventDelivery.TenantProbe.DocObservation`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DocObservation {
    pub seen: bool,
    pub admitted: bool,
    pub suppressed_at_rev: Option<u64>,
    pub probe_count: u64,
    pub defer_count: u64,
}

impl DocObservation {
    pub fn is_suppressed_at(&self, auth_rev: u64) -> bool {
        self.suppressed_at_rev == Some(auth_rev)
    }
}

/// Lean `EventDelivery.TenantProbe.stepDoc`.
pub fn step_doc_observation(
    mode: ProbeMode,
    actor_tenant_active: bool,
    source_tenant_active: bool,
    obs: DocObservation,
    auth_rev: u64,
    outcome: ProbeOutcomeKind,
    admitted: bool,
) -> DocObservation {
    match decide_actor_probe(
        mode,
        actor_tenant_active,
        source_tenant_active,
        obs.seen,
        obs.is_suppressed_at(auth_rev),
        outcome,
    ) {
        ActorProbeAction::SkipTenantSuspended
        | ActorProbeAction::SkipAlreadySeen
        | ActorProbeAction::SkipSuppressedAtCurrentAuthRev => obs,
        ActorProbeAction::Deliver => {
            if admitted {
                DocObservation {
                    seen: true,
                    admitted: true,
                    suppressed_at_rev: None,
                    probe_count: obs.probe_count + 1,
                    defer_count: obs.defer_count,
                }
            } else {
                DocObservation {
                    probe_count: obs.probe_count + 1,
                    ..obs
                }
            }
        }
        ActorProbeAction::SettleFilterMiss => DocObservation {
            seen: true,
            suppressed_at_rev: None,
            probe_count: obs.probe_count + 1,
            ..obs
        },
        ActorProbeAction::SuppressAtCurrentAuthRev => DocObservation {
            suppressed_at_rev: Some(auth_rev),
            probe_count: obs.probe_count + 1,
            ..obs
        },
        ActorProbeAction::DeferUnreadableSpin => DocObservation {
            probe_count: obs.probe_count + 1,
            defer_count: obs.defer_count + 1,
            ..obs
        },
        ActorProbeAction::RetryTransient => DocObservation {
            probe_count: obs.probe_count + 1,
            ..obs
        },
    }
}

/// Lean `EventDelivery.TenantProbe.ArrivalSlot`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrivalSlot {
    pub pos: u64,
    pub doc_id: String,
}

/// Lean `EventDelivery.TenantProbe.isContiguousFrom`.
pub fn is_contiguous_from(mut expected: u64, journal: &[ArrivalSlot]) -> bool {
    for slot in journal {
        if slot.pos != expected {
            return false;
        }
        expected += 1;
    }
    true
}

/// Advance `cursor` across a contiguous slice starting at `start_pos` where
/// every slot's observation has `seen == true`; never skips past a suppressed,
/// unseen, or missing slot (Lean `EventDelivery.TenantProbe.advanceCursorPrefix`).
pub fn advance_cursor_prefix_from<F>(
    start_pos: u64,
    docs: F,
    mut cursor: u64,
    journal: &[ArrivalSlot],
) -> u64
where
    F: Fn(&str) -> bool,
{
    if !is_contiguous_from(start_pos, journal) {
        return cursor;
    }
    for slot in journal {
        if slot.pos <= cursor {
            continue;
        }
        if docs(&slot.doc_id) {
            cursor = slot.pos;
        } else {
            break;
        }
    }
    cursor
}

/// Lean `EventDelivery.TenantProbe.advanceCursorPrefix`: advances `cursor` only
/// across a contiguous journal starting at `1` where every slot's observation
/// has `seen == true`; never skips past a suppressed or unseen slot and rejects
/// partial slices.
pub fn advance_cursor_prefix<F>(docs: F, cursor: u64, journal: &[ArrivalSlot]) -> u64
where
    F: Fn(&str) -> bool,
{
    advance_cursor_prefix_from(1, docs, cursor, journal)
}

/// Outcome of probing a source document inside a read snapshot, carrying the
/// composite version CID on a match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceProbeResult {
    Matched(String),
    FilterMiss,
    Unreadable,
}

impl SourceProbeResult {
    pub fn outcome(&self) -> SourceProbeOutcome {
        match self {
            Self::Matched(_) => SourceProbeOutcome::Matched,
            Self::FilterMiss => SourceProbeOutcome::FilterMiss,
            Self::Unreadable => SourceProbeOutcome::Unreadable,
        }
    }
}

fn has_effective_filter(filter: Option<&str>) -> bool {
    filter
        .map(str::trim)
        .is_some_and(|trimmed| !trimmed.is_empty() && trimmed != "{}")
}

/// Probes `doc_id` in `collection` inside one snapshot transaction, separating
/// a genuine filter miss (document readable without filter) from an ACP-denied
/// or absent read (`SourceProbeResult::Unreadable`).
pub async fn probe_document_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    filter: Option<&str>,
) -> Result<SourceProbeResult> {
    gents_store::graphql::validate_collection_identifier(collection)?;
    let policy_protected = !txn.collection_has_no_document_policy(collection);
    let has_filter = has_effective_filter(filter);
    let combined = gents_store::graphql::selection_filter(filter, Some(("_docID", doc_id)))?;
    let matched_query = format!(
        "{{{collection}(filter:{combined},limit:1){{_docID _version{{cid height fieldName}}}}}}"
    );
    let matched_response = txn.execute(&matched_query).await?;
    let matched_rows = matched_response["data"][collection]
        .as_array()
        .context("event selection probe omitted rows")?;
    if let Some(row) = matched_rows.first() {
        let cid = gents_store::graphql::document_composite_version(row, "event selection probe")?
            .context("event source lacks composite version")?
            .cid;
        debug_assert_eq!(
            classify_probe(policy_protected, has_filter, true, true),
            SourceProbeOutcome::Matched
        );
        return Ok(SourceProbeResult::Matched(cid));
    }
    let visible = if policy_protected && has_filter {
        let visible_query = format!(
            "{{{collection}(filter:{{_docID:{{_eq:\"{}\"}}}},limit:1){{_docID}}}}",
            escape_graphql_string(doc_id)
        );
        let visible_response = txn.execute(&visible_query).await?;
        !visible_response["data"][collection]
            .as_array()
            .context("event visibility probe omitted rows")?
            .is_empty()
    } else {
        false
    };
    Ok(
        match classify_probe(policy_protected, has_filter, visible, false) {
            SourceProbeOutcome::FilterMiss => SourceProbeResult::FilterMiss,
            SourceProbeOutcome::Unreadable => SourceProbeResult::Unreadable,
            SourceProbeOutcome::Matched => unreachable!("empty match never classifies as matched"),
        },
    )
}

/// Receiving-node offsets must not replicate with shared EventSource configuration.
#[derive(Debug)]
pub struct CursorRecord {
    pub doc_id: String,
    pub cursor: EventSourceCursor,
}

/// Outcome of seeding an `EventSourceCursor` inside a configuration
/// transaction.
pub(crate) enum SeededCursor {
    Immediate(CursorRecord),
    Deferred,
}

/// The consumer configuration a checkpoint is admitted against, resolved by
/// the documents owner inside the same transaction as the journal reads.
pub(crate) struct ResolvedConsumerBinding {
    pub agent_did: String,
    pub enabled: bool,
    pub serial: bool,
    pub filter: Option<String>,
}

#[derive(Debug)]
pub(crate) enum CursorLoad {
    Found(CursorRecord),
    UndecodableContained { doc_id: String },
    Absent,
}

#[cfg(test)]
impl CursorLoad {
    pub(crate) fn doc_id(&self) -> Option<&str> {
        match self {
            Self::Found(record) => Some(&record.doc_id),
            Self::UndecodableContained { doc_id } => Some(doc_id),
            Self::Absent => None,
        }
    }
}

async fn admitted_cursor_rows(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<(
    Vec<(String, serde_json::Value)>,
    rapidhash::RapidHashSet<String>,
)> {
    use gents_protocol::document_query::{
        fields::event_source_cursor as fields, Filter, Query, Selection,
    };

    let key = consumer.cursor_key(owner, collection);
    let rendered = Query::select(
        Selection::doc_id()
            .field(fields::CURSOR_KEY)
            .field(fields::OWNER_DID)
            .field(fields::CONSUMER)
            .field(fields::SOURCE_COLLECTION)
            .field(fields::AFTER),
    )
    .filter(Filter::eq(fields::CURSOR_KEY, &key))
    .limit(2)
    .render();
    let (response, contained) = txn
        .admitted_rendered(owner, &rendered, &["EventSourceCursor"])
        .await?;
    let rows = response["data"]["EventSourceCursor"]
        .as_array()
        .context("cursor query omitted rows")?;
    let mut scoped = Vec::with_capacity(rows.len());
    for row in rows {
        let doc_id = row["_docID"]
            .as_str()
            .context("arrival cursor lacks document ID")?
            .to_owned();
        anyhow::ensure!(
            EventConsumer::verified_cursor_scope(owner, row).is_some_and(
                |(row_consumer, row_collection)| {
                    &row_consumer == consumer && row_collection == collection
                }
            ),
            "arrival cursor scope disagrees with its key"
        );
        scoped.push((doc_id, row.clone()));
    }
    Ok((scoped, contained))
}

pub(crate) async fn admitted_doc_id_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<Option<String>> {
    let (rows, _) = admitted_cursor_rows(txn, owner, consumer, collection).await?;
    anyhow::ensure!(rows.len() <= 1, "arrival cursor must resolve uniquely");
    Ok(rows.into_iter().next().map(|(doc_id, _)| doc_id))
}

pub(crate) async fn inspect_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<CursorLoad> {
    let (rows, contained) = admitted_cursor_rows(txn, owner, consumer, collection).await?;
    let mut records = Vec::with_capacity(rows.len());
    let mut undecodable_contained = Vec::new();
    for (doc_id, row) in rows {
        let decode = || -> Result<EventSourceCursor> {
            let mut value = row;
            value
                .as_object_mut()
                .context("cursor must be an object")?
                .remove("_docID");
            let cursor: EventSourceCursor =
                serde_json::from_value(value).context("invalid persisted arrival cursor")?;
            let _: u64 = cursor
                .after
                .parse()
                .context("arrival cursor after is not a valid position")?;
            Ok(cursor)
        };
        match decode() {
            Ok(cursor) => records.push(CursorRecord { doc_id, cursor }),
            Err(error)
                if contained.contains(&doc_id)
                    || (txn.is_client()
                        && !txn
                            .documents_owned_by_actor(
                                "EventSourceCursor",
                                std::slice::from_ref(&doc_id),
                            )
                            .await?
                            .contains(&doc_id)) =>
            {
                tracing::warn!(
                    doc_id = %doc_id,
                    error = %format!("{error:#}"),
                    "leaving out a contained arrival cursor that does not decode"
                );
                undecodable_contained.push(doc_id);
            }
            Err(error) => return Err(error),
        }
    }
    anyhow::ensure!(records.len() <= 1, "arrival cursor must resolve uniquely");
    if let Some(record) = records.into_iter().next() {
        return Ok(CursorLoad::Found(record));
    }
    anyhow::ensure!(
        undecodable_contained.len() <= 1,
        "arrival cursor must resolve uniquely"
    );
    if let Some(doc_id) = undecodable_contained.into_iter().next() {
        return Ok(CursorLoad::UndecodableContained { doc_id });
    }
    Ok(CursorLoad::Absent)
}

pub async fn load_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<Option<CursorRecord>> {
    match inspect_for_source(txn, owner, consumer, collection).await? {
        CursorLoad::Found(record) => Ok(Some(record)),
        CursorLoad::UndecodableContained { .. } | CursorLoad::Absent => Ok(None),
    }
}

pub(crate) fn seed_after(head: Option<&str>) -> String {
    head.unwrap_or("0").to_owned()
}

/// The caller has checked that no cursor exists and resolved
/// `writer_agent_did`, the consumer's selected Agent, in this transaction.
pub(crate) async fn seed_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    writer_agent_did: &str,
    node_binding: Option<&super::ConfigurationNodeBinding>,
) -> Result<SeededCursor> {
    let key = consumer.cursor_key(owner, collection);
    let schema = txn
        .execute(
            &gents_store::config_client::schema_introspection::introspection_query(collection)?,
        )
        .await?;
    let head = if gents_store::config_client::schema_introspection::parse_collection_schema(
        schema.get("data"),
    )
    .is_some()
    {
        let response = txn
            .execute(&format!(
                "{{ _documentArrivals(collection: \"{}\", after: \"0\", limit: 1) {{ head }} }}",
                escape_graphql_string(collection)
            ))
            .await?;
        Some(
            response["data"]["_documentArrivals"]["head"]
                .as_str()
                .context("arrival journal omitted head")?
                .to_owned(),
        )
    } else {
        None
    };
    let after = seed_after(head.as_deref());
    let mut cursor = EventSourceCursor {
        cursor_key: key,
        owner_did: owner.into(),
        consumer: consumer.clone(),
        source_collection: collection.into(),
        after: after.clone(),
    };
    if consumer.tenant_id().is_none() {
        let seed = gents_protocol::owner_staged::SeedEventCursorRequest {
            owner_did: owner.into(),
            consumer: consumer.clone(),
            source_collection: collection.into(),
            after,
            writer_agent_did: writer_agent_did.into(),
        };
        match txn.seed_node_event_source_cursor(&seed).await? {
            gents_store::config_client::EventCursorSeedOutcome::Staged { doc_id, after } => {
                cursor.after = after;
                return Ok(SeededCursor::Immediate(CursorRecord { doc_id, cursor }));
            }
            gents_store::config_client::EventCursorSeedOutcome::Deferred => {
                return Ok(SeededCursor::Deferred);
            }
            gents_store::config_client::EventCursorSeedOutcome::Direct => {}
        }
    }
    let response = txn.execute_client_signed_create(
        "mutation($input: EventSourceCursorMutationInputArg!) {create_EventSourceCursor(input: $input) {_docID}}",
        &json!({"input": cursor}), gents_protocol::schemas::EVENT_SOURCE_CURSOR,
    ).await?;
    let doc_id = gents_store::graphql::created_doc_id(&response, "EventSourceCursor")?;
    let (parent_rel, parent_res, parent_doc) =
        super::desired_state::resolve_parent_resource_in_txn(
            txn,
            owner,
            consumer.tenant_id(),
            node_binding,
        )
        .await?;
    let agent = identity::Did::new(writer_agent_did)?;
    txn.add_resource_relationship(
        "EventSourceCursor",
        &doc_id,
        parent_rel,
        parent_res,
        &parent_doc,
    )
    .await?;
    txn.add_actor_relationship("EventSourceCursor", &doc_id, "writer", &agent)
        .await?;
    Ok(SeededCursor::Immediate(CursorRecord { doc_id, cursor }))
}

pub(crate) async fn load_or_seed_for_source_as(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    writer_agent_did: &str,
    node_binding: Option<&super::ConfigurationNodeBinding>,
) -> Result<CursorRecord> {
    match inspect_for_source(txn, owner, consumer, collection).await? {
        CursorLoad::Found(record) => return Ok(record),
        CursorLoad::UndecodableContained { doc_id } => {
            anyhow::bail!(
                "admitted arrival cursor {doc_id} cannot be decoded; refusing to duplicate cursor_key"
            );
        }
        CursorLoad::Absent => {}
    }
    match seed_for_source(
        txn,
        owner,
        consumer,
        collection,
        writer_agent_did,
        node_binding,
    )
    .await?
    {
        SeededCursor::Immediate(record) => Ok(record),
        SeededCursor::Deferred => {
            anyhow::bail!(
                "arrival cursor seed was deferred over HTTP before document ID was available"
            )
        }
    }
}

pub(crate) async fn persist_checkpoint(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    expected_collection: &str,
    after: &str,
    writer_agent_did: &str,
) -> Result<()> {
    let record = load_or_seed_for_source_as(
        txn,
        owner,
        consumer,
        expected_collection,
        writer_agent_did,
        None,
    )
    .await?;
    anyhow::ensure!(
        record.cursor.source_collection == expected_collection,
        "arrival source changed while fire was admitted"
    );
    let old: u64 = record
        .cursor
        .after
        .parse()
        .context("invalid saved arrival position")?;
    let next: u64 = after.parse().context("invalid new arrival position")?;
    if next > old {
        txn.execute(&format!("mutation {{update_EventSourceCursor(docID: \"{}\", input: {{after: \"{}\"}}) {{_docID}}}}",
            escape_graphql_string(&record.doc_id), escape_graphql_string(after))).await?;
    }
    Ok(())
}

/// Completeness comes from the native receiving-node journal, within the same
/// transaction as the persisted binding, filter, receipts and checkpoint.
/// The caller has resolved `binding` in this transaction and checked that its
/// selected Agent is the actor and its source is this ungrouped collection.
pub(crate) async fn checkpoint_prefix_for_binding(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    through: &str,
    legacy_serial_busy: bool,
    binding: &ResolvedConsumerBinding,
) -> Result<bool> {
    let ResolvedConsumerBinding {
        enabled,
        serial,
        filter,
        agent_did,
        ..
    } = binding;
    let (enabled, serial) = (*enabled, *serial);
    gents_store::graphql::validate_collection_identifier(collection)?;
    let record =
        load_or_seed_for_source_as(txn, owner, consumer, collection, agent_did, None).await?;
    let mut after: u64 = record
        .cursor
        .after
        .parse()
        .context("invalid saved arrival position")?;
    let through_position: u64 = through.parse().context("invalid checkpoint position")?;
    if through_position < after {
        return Ok(false);
    }
    let serial_exclusion = legacy_serial_busy && enabled && serial;
    let mut excluded_busy = false;
    loop {
        let response = txn.execute(&format!(
            "{{ _documentArrivals(collection: \"{}\", after: \"{}\", limit: 128) {{ head next entries {{ cursor docID }} }} }}",
            escape_graphql_string(collection), after)).await?;
        let page = &response["data"]["_documentArrivals"];
        let head: u64 = page["head"]
            .as_str()
            .context("journal omitted head")?
            .parse()?;
        if through_position > head {
            return Ok(false);
        }
        if through_position == after {
            break;
        }
        let next: u64 = page["next"]
            .as_str()
            .context("journal omitted next")?
            .parse()?;
        anyhow::ensure!(
            next > after && next <= head,
            "journal failed to advance a complete prefix"
        );
        let entries = page["entries"]
            .as_array()
            .context("journal omitted entries")?;
        let mut page_slots = Vec::with_capacity(entries.len());
        let mut settled_docs = rapidhash::RapidHashSet::default();
        for entry in entries {
            let position: u64 = entry["cursor"]
                .as_str()
                .context("arrival omitted cursor")?
                .parse()?;
            if position > through_position {
                break;
            }
            anyhow::ensure!(
                position > after && position <= next,
                "arrival outside native page"
            );
            let doc_id = entry["docID"]
                .as_str()
                .context("arrival omitted document ID")?;
            page_slots.push(ArrivalSlot {
                pos: position,
                doc_id: doc_id.to_owned(),
            });
            if admitted_arrival(txn, owner, consumer, collection, doc_id).await? {
                settled_docs.insert(doc_id.to_owned());
                continue;
            }
            if !enabled {
                return Ok(false);
            }
            let outcome = probe_document_in_txn(txn, collection, doc_id, filter.as_deref())
                .await?
                .outcome();
            let stepped = step_doc_observation(
                ProbeMode::BoundedAtAuthRev,
                true,
                true,
                DocObservation::default(),
                0,
                ProbeOutcomeKind::from_source_probe(outcome),
                false,
            );
            if stepped.seen {
                settled_docs.insert(doc_id.to_owned());
                continue;
            }
            if outcome == SourceProbeOutcome::Matched
                && serial_exclusion
                && !excluded_busy
                && position == through_position
            {
                excluded_busy = true;
                settled_docs.insert(doc_id.to_owned());
                continue;
            }
            return Ok(false);
        }
        let end = next.min(through_position);
        let expected_len = usize::try_from(end.saturating_sub(after)).unwrap_or(usize::MAX);
        if page_slots.len() != expected_len {
            return Ok(false);
        }
        let advanced = advance_cursor_prefix_from(
            after.saturating_add(1),
            |doc_id| settled_docs.contains(doc_id),
            after,
            &page_slots,
        );
        if advanced != end {
            return Ok(false);
        }
        after = advanced;
    }
    persist_checkpoint(txn, owner, consumer, collection, through, agent_did).await?;
    Ok(true)
}

/// Whether `source_doc_id` already has a committed admission receipt for `consumer`.
pub async fn arrival_admitted(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    source_collection: &str,
    source_doc_id: &str,
) -> Result<bool> {
    admitted_arrival(txn, owner, consumer, source_collection, source_doc_id).await
}

async fn admitted_arrival(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    source_collection: &str,
    source_doc_id: &str,
) -> Result<bool> {
    let trigger_id = match consumer {
        EventConsumer::Trigger { trigger_id } => trigger_id.as_str(),
        EventConsumer::CallbackBinding { binding_id } => {
            return admitted_callback_arrival(
                txn,
                owner,
                binding_id,
                source_collection,
                source_doc_id,
            )
            .await;
        }
    };
    let (_, logical_trigger_id) =
        gents_protocol::trigger_delivery::split_scoped_automation_key(trigger_id);
    let identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: owner.into(),
        trigger_id: trigger_id.into(),
        source_collection: source_collection.into(),
        source_doc_id: source_doc_id.into(),
    };
    let fire_key = identity.fire_key();
    let request_id = identity.request_id();
    let receipt = txn.execute(&format!(
        "{{ TriggerFire(filter: {{fire_key: {{_eq: \"{}\"}}}}) {{ _docID owner_did trigger_id source_collection source_doc_id request_id session_id }} }}",
        escape_graphql_string(&fire_key))).await?;
    let receipts = receipt["data"]["TriggerFire"]
        .as_array()
        .context("receipt query omitted rows")?;
    let receipt_ids: Vec<String> = receipts
        .iter()
        .filter_map(|receipt| receipt["_docID"].as_str().map(str::to_owned))
        .collect();
    let owned = txn
        .documents_owned_by_actor("TriggerFire", &receipt_ids)
        .await?;
    let receipts: Vec<_> = receipts
        .iter()
        .filter(|receipt| {
            receipt["_docID"]
                .as_str()
                .is_some_and(|doc_id| owned.contains(doc_id))
        })
        .collect();
    if receipts.is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(
        receipts.len() == 1
            && receipts[0]["request_id"] == request_id
            && receipts[0]["owner_did"] == owner
            && receipts[0]["trigger_id"] == logical_trigger_id
            && receipts[0]["source_collection"] == source_collection
            && receipts[0]["source_doc_id"] == source_doc_id,
        "arrival receipt disagrees with canonical identity"
    );
    let request = txn.execute(&format!(
        "{{ AgentRequest(filter: {{node_did: {{_eq: \"{}\"}}, request_id: {{_eq: \"{}\"}}, {}}}, limit: 2) {{ _docID }} }}",
        escape_graphql_string(owner), escape_graphql_string(&request_id),
        gents_protocol::session::filed_under_filter(
            owner,
            receipts[0]["session_id"].as_str().context("arrival receipt names no session")?,
        ))).await?;
    Ok(request["data"]["AgentRequest"]
        .as_array()
        .context("request query omitted rows")?
        .len()
        == 1)
}

/// Whether the Agent's own invocation records the arrival. Another author's
/// invocation may carry the same key and says nothing about it.
async fn admitted_callback_arrival(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    binding_id: &str,
    source_collection: &str,
    source_doc_id: &str,
) -> Result<bool> {
    let key = gents_protocol::trigger_delivery::idempotency_key(
        binding_id,
        source_collection,
        source_doc_id,
    );
    let mut response = txn
        .execute(&format!(
            "{{ CallbackInvocation(filter: {{owner_node_did: {{_eq: \"{}\"}}, idempotency_key: {{_eq: \"{}\"}}}}) {{ _docID origin claimed_at claimed_callback }} }}",
            escape_graphql_string(owner),
            escape_graphql_string(&key),
        ))
        .await?;
    txn.retain_rows_owned_by_actor(&mut response, "CallbackInvocation")
        .await?;
    let rows = response["data"]["CallbackInvocation"]
        .as_array()
        .context("callback receipt query omitted rows")?;
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let origin: crate::CallbackInvocationOrigin =
        serde_json::from_value(row["origin"].clone()).context("invalid callback receipt origin")?;
    anyhow::ensure!(
        rows.len() == 1
            && matches!(
                origin,
                crate::CallbackInvocationOrigin::Event {
                    binding_id: ref binding,
                    source_collection: ref collection,
                    source_doc_id: ref doc,
                    ..
                } if binding == binding_id && collection == source_collection && doc == source_doc_id
            ),
        "callback receipt disagrees with its arrival"
    );
    Ok(callback_claim_recorded(row))
}

fn callback_claim_recorded(row: &serde_json::Value) -> bool {
    row["claimed_at"].as_str().is_some() && row["claimed_callback"].as_str().is_some()
}

#[cfg(test)]
mod tests;
