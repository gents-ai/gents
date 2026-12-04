use anyhow::{Context, Result};
use gents_protocol::event_delivery::EventConsumer;
use gents_protocol::trigger_delivery::EventSourceCursor;
use gents_store::config_client::document_journal::{
    DocumentArrival, DocumentJournalPage, DocumentUpdate, DocumentUpdateVersion,
};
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

pub enum UpdateProbe {
    Matched(DocumentUpdateVersion),
    FilterMiss,
    Unreadable,
}

impl UpdateProbe {
    pub fn outcome(&self) -> SourceProbeOutcome {
        match self {
            Self::Matched(_) => SourceProbeOutcome::Matched,
            Self::FilterMiss => SourceProbeOutcome::FilterMiss,
            Self::Unreadable => SourceProbeOutcome::Unreadable,
        }
    }
}

pub async fn probe_update_in_txn(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    update: &DocumentUpdate,
    fields: &[&str],
    filter: Option<&str>,
) -> Result<UpdateProbe> {
    if let Some(version) = txn
        .document_update_version(collection, update, fields, filter)
        .await?
    {
        return Ok(UpdateProbe::Matched(version));
    }
    let has_filter = has_effective_filter(filter);
    let visible = has_filter
        && txn
            .document_update_version(collection, update, &[], None)
            .await?
            .is_some();
    Ok(match classify_probe(true, has_filter, visible, false) {
        SourceProbeOutcome::FilterMiss => UpdateProbe::FilterMiss,
        SourceProbeOutcome::Unreadable => UpdateProbe::Unreadable,
        SourceProbeOutcome::Matched => unreachable!("empty match never classifies as matched"),
    })
}

/// Receiving-node offsets must not replicate with shared EventSource configuration.
pub struct CursorRecord {
    pub doc_id: String,
    pub cursor: EventSourceCursor,
}

/// The consumer configuration a checkpoint is admitted against, resolved by
/// the documents owner inside the same transaction as the journal reads.
pub(crate) struct ResolvedConsumerBinding {
    pub agent_did: String,
    pub enabled: bool,
    pub serial: bool,
    pub filter: Option<String>,
    pub journal: CursorJournal,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CursorJournal {
    Arrivals,
    Updates,
}

enum JournalEntry {
    Created(DocumentArrival),
    Updated(DocumentUpdate),
}

impl JournalEntry {
    fn arrival(&self) -> &DocumentArrival {
        match self {
            Self::Created(arrival) => arrival,
            Self::Updated(update) => &update.arrival,
        }
    }

    fn update_cid(&self) -> Option<&str> {
        match self {
            Self::Created(_) => None,
            Self::Updated(update) => Some(&update.cid),
        }
    }

    async fn probe(
        &self,
        txn: &ConfigApplyTxn<'_>,
        collection: &str,
        filter: Option<&str>,
    ) -> Result<SourceProbeOutcome> {
        Ok(match self {
            Self::Created(arrival) => {
                probe_document_in_txn(txn, collection, &arrival.doc_id, filter)
                    .await?
                    .outcome()
            }
            Self::Updated(update) => probe_update_in_txn(txn, collection, update, &[], filter)
                .await?
                .outcome(),
        })
    }
}

impl CursorJournal {
    pub(crate) fn from_event_kind(kind: Option<&str>) -> Result<Self> {
        match kind {
            None | Some("created") => Ok(Self::Arrivals),
            Some("updated") => Ok(Self::Updates),
            Some(_) => anyhow::bail!("unsupported event kind for journal cursor"),
        }
    }

    fn key_suffix(self) -> Option<&'static str> {
        match self {
            Self::Arrivals => None,
            Self::Updates => Some("updated"),
        }
    }

    async fn page(
        self,
        txn: &ConfigApplyTxn<'_>,
        collection: &str,
        after: u64,
    ) -> Result<DocumentJournalPage<JournalEntry>> {
        Ok(match self {
            Self::Arrivals => {
                let page = txn.document_arrivals(collection, after, 128).await?;
                DocumentJournalPage {
                    head: page.head,
                    next: page.next,
                    entries: page
                        .entries
                        .into_iter()
                        .map(JournalEntry::Created)
                        .collect(),
                }
            }
            Self::Updates => {
                let page = txn.document_updates(collection, after, 128).await?;
                DocumentJournalPage {
                    head: page.head,
                    next: page.next,
                    entries: page
                        .entries
                        .into_iter()
                        .map(JournalEntry::Updated)
                        .collect(),
                }
            }
        })
    }

    async fn head(self, txn: &ConfigApplyTxn<'_>, collection: &str) -> Result<u64> {
        Ok(match self {
            Self::Arrivals => txn.document_arrivals(collection, 0, 1).await?.head,
            Self::Updates => txn.document_updates(collection, 0, 1).await?.head,
        })
    }
}

fn cursor_key(
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    journal: CursorJournal,
) -> String {
    let (namespace, id) = match consumer {
        EventConsumer::Trigger { trigger_id } => ("arrival-cursor", trigger_id),
        EventConsumer::CallbackBinding { binding_id } => ("callback-arrival-cursor", binding_id),
    };
    let mut components = vec![owner, id.as_str(), collection];
    components.extend(journal.key_suffix());
    gents_protocol::trigger_delivery::durable_fire_key(namespace, &components)
}

pub async fn load_for_source(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
) -> Result<Option<CursorRecord>> {
    load_for_journal(txn, owner, consumer, collection, CursorJournal::Arrivals).await
}

pub(crate) async fn load_for_journal(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    journal: CursorJournal,
) -> Result<Option<CursorRecord>> {
    let key = cursor_key(owner, consumer, collection, journal);
    let response = txn.execute(&format!("{{ EventSourceCursor(filter: {{cursor_key: {{_eq: \"{}\"}}}}, limit: 2) {{ _docID cursor_key owner_did consumer source_collection after }} }}", escape_graphql_string(&key))).await?;
    let rows = response["data"]["EventSourceCursor"]
        .as_array()
        .context("cursor query omitted rows")?;
    anyhow::ensure!(rows.len() <= 1, "arrival cursor must resolve uniquely");
    if let Some(row) = rows.first() {
        let doc_id = row["_docID"]
            .as_str()
            .context("arrival cursor lacks document ID")?
            .to_owned();
        let mut value = row.clone();
        value
            .as_object_mut()
            .context("cursor must be an object")?
            .remove("_docID");
        let cursor: EventSourceCursor =
            serde_json::from_value(value).context("invalid persisted arrival cursor")?;
        anyhow::ensure!(
            cursor.cursor_key == key
                && cursor.owner_did == owner
                && &cursor.consumer == consumer
                && cursor.source_collection == collection,
            "arrival cursor scope disagrees with its key"
        );
        return Ok(Some(CursorRecord { doc_id, cursor }));
    }
    Ok(None)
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
    journal: CursorJournal,
    writer_agent_did: &str,
    node_binding: Option<&super::ConfigurationNodeBinding>,
) -> Result<CursorRecord> {
    let key = cursor_key(owner, consumer, collection, journal);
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
        Some(journal.head(txn, collection).await?.to_string())
    } else {
        None
    };
    let after = seed_after(head.as_deref());
    let cursor = EventSourceCursor {
        cursor_key: key,
        owner_did: owner.into(),
        consumer: consumer.clone(),
        source_collection: collection.into(),
        after,
    };
    let response = txn.execute_client_signed_create(
        "mutation($input: EventSourceCursorMutationInputArg!) {create_EventSourceCursor(input: $input) {_docID}}",
        &json!({"input": cursor}), gents_protocol::schemas::EVENT_SOURCE_CURSOR,
    ).await?;
    let doc_id = gents_store::graphql::created_doc_id(&response, "EventSourceCursor")?;
    let node_doc = super::configuration_node_doc(txn, owner, node_binding).await?;
    let agent = identity::Did::new(writer_agent_did)?;
    txn.add_resource_relationship("EventSourceCursor", &doc_id, "parent", "nodes", &node_doc)
        .await?;
    txn.add_actor_relationship("EventSourceCursor", &doc_id, "writer", &agent)
        .await?;
    Ok(CursorRecord { doc_id, cursor })
}

pub(crate) async fn load_or_seed_for_source_as(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    journal: CursorJournal,
    writer_agent_did: &str,
    node_binding: Option<&super::ConfigurationNodeBinding>,
) -> Result<CursorRecord> {
    if let Some(record) = load_for_journal(txn, owner, consumer, collection, journal).await? {
        return Ok(record);
    }
    seed_for_source(
        txn,
        owner,
        consumer,
        collection,
        journal,
        writer_agent_did,
        node_binding,
    )
    .await
}

pub(crate) async fn persist_checkpoint(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    expected_collection: &str,
    after: &str,
    journal: CursorJournal,
    writer_agent_did: &str,
) -> Result<()> {
    let record = load_or_seed_for_source_as(
        txn,
        owner,
        consumer,
        expected_collection,
        journal,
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
        journal,
    } = binding;
    let (enabled, serial) = (*enabled, *serial);
    gents_store::graphql::validate_collection_identifier(collection)?;
    let record =
        load_or_seed_for_source_as(txn, owner, consumer, collection, *journal, agent_did, None)
            .await?;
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
        let page = journal.page(txn, collection, after).await?;
        let head = page.head;
        if through_position > head {
            return Ok(false);
        }
        if through_position == after {
            break;
        }
        let next = page.next;
        anyhow::ensure!(
            next > after && next <= head,
            "journal failed to advance a complete prefix"
        );
        let mut visible = 0u64;
        for entry in page.entries {
            let arrival = entry.arrival();
            let position = arrival.cursor;
            if position > through_position {
                break;
            }
            anyhow::ensure!(
                position > after && position <= next,
                "arrival outside native page"
            );
            visible += 1;
            if event_admitted(
                txn,
                owner,
                consumer,
                collection,
                &arrival.doc_id,
                entry.update_cid(),
            )
            .await?
            {
                continue;
            }
            if !enabled {
                return Ok(false);
            }
            let outcome = entry.probe(txn, collection, filter.as_deref()).await?;
            if cursor_may_advance(true, outcome, false) {
                continue;
            }
            if outcome == SourceProbeOutcome::Matched
                && serial_exclusion
                && !excluded_busy
                && position == through_position
            {
                excluded_busy = true;
                continue;
            }
            return Ok(false);
        }
        let end = next.min(through_position);
        let all_visible = visible == end - after;
        if !cursor_may_advance(all_visible, SourceProbeOutcome::FilterMiss, false) {
            return Ok(false);
        }
        after = end;
    }
    persist_checkpoint(
        txn, owner, consumer, collection, through, *journal, agent_did,
    )
    .await?;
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
    event_admitted(txn, owner, consumer, source_collection, source_doc_id, None).await
}

pub async fn event_admitted(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    consumer: &EventConsumer,
    source_collection: &str,
    source_doc_id: &str,
    source_update_cid: Option<&str>,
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
                source_update_cid,
            )
            .await;
        }
    };
    let identity = gents_protocol::trigger_delivery::FireIdentity {
        owner_did: owner.into(),
        trigger_id: trigger_id.into(),
        source_collection: source_collection.into(),
        source_doc_id: source_doc_id.into(),
        source_update_cid: source_update_cid.map(str::to_owned),
    };
    let fire_key = identity.fire_key();
    let request_id = identity.request_id();
    let receipt = txn.execute(&format!(
        "{{ TriggerFire(filter: {{fire_key: {{_eq: \"{}\"}}}}, limit: 2) {{ owner_did trigger_id source_collection source_doc_id source_update_cid request_id }} }}",
        escape_graphql_string(&fire_key))).await?;
    let receipts = receipt["data"]["TriggerFire"]
        .as_array()
        .context("receipt query omitted rows")?;
    if receipts.is_empty() {
        return Ok(false);
    }
    anyhow::ensure!(
        receipts.len() == 1
            && receipts[0]["request_id"] == request_id
            && receipts[0]["owner_did"] == owner
            && receipts[0]["trigger_id"] == trigger_id
            && receipts[0]["source_collection"] == source_collection
            && receipts[0]["source_doc_id"] == source_doc_id
            && receipts[0].get("source_update_cid") == Some(&json!(source_update_cid)),
        "arrival receipt disagrees with canonical identity"
    );
    let request = txn.execute(&format!(
        "{{ AgentRequest(filter: {{node_did: {{_eq: \"{}\"}}, request_id: {{_eq: \"{}\"}}}}, limit: 2) {{ _docID }} }}",
        escape_graphql_string(owner), escape_graphql_string(&request_id))).await?;
    Ok(request["data"]["AgentRequest"]
        .as_array()
        .context("request query omitted rows")?
        .len()
        == 1)
}

async fn admitted_callback_arrival(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    binding_id: &str,
    source_collection: &str,
    source_doc_id: &str,
    source_update_cid: Option<&str>,
) -> Result<bool> {
    if source_update_cid.is_some() {
        return Ok(false);
    }
    let key = gents_protocol::trigger_delivery::idempotency_key(
        binding_id,
        source_collection,
        source_doc_id,
    );
    let response = txn
        .execute(&format!(
            "{{ CallbackInvocation(filter: {{owner_node_did: {{_eq: \"{}\"}}, idempotency_key: {{_eq: \"{}\"}}}}, limit: 2) {{ origin claimed_at claimed_callback }} }}",
            escape_graphql_string(owner),
            escape_graphql_string(&key),
        ))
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
