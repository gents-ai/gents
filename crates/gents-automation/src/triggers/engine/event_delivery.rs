use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use gents_protocol::event_delivery::{EventConsumer, EventGroupState};
#[cfg(test)]
use gents_store::node_scope::ContextCalls as _;
use serde_json::{json, Value};

use super::event_source::SourceSchemaCache;
use gents_documents::automation::{ResolvedEventTrigger, MAX_EVENT_TRIGGER_GROUP_DOCS};
use gents_documents::{CallbackBinding, EventGroupCount, EventSource};
use gents_store::graphql::escape_graphql_string;

const GROUP_RECOVERY_PAGE_SIZE: usize = 256;

#[cfg(test)]
#[path = "event_delivery/ownership_tests.rs"]
mod ownership_tests;
pub(crate) mod source_scan;

#[derive(Clone, Copy)]
pub(crate) enum Delivery<'a> {
    Trigger {
        node_did: &'a str,
        trigger: &'a ResolvedEventTrigger,
    },
    Callback {
        binding: &'a CallbackBinding,
        source: &'a EventSource,
    },
}
impl Delivery<'_> {
    pub(super) fn actor(&self) -> Result<Option<identity::Did>> {
        match self {
            Self::Trigger { trigger, .. } => {
                Ok(Some(identity::Did::new(trigger.task.agent_did.clone())?))
            }
            Self::Callback { binding, .. } => {
                Ok(Some(identity::Did::new(binding.agent_did.clone())?))
            }
        }
    }

    pub(crate) fn owner(&self) -> &str {
        match self {
            Self::Trigger { node_did, .. } => node_did,
            Self::Callback { binding, .. } => &binding.node_did,
        }
    }
    pub(crate) fn consumer(&self) -> EventConsumer {
        match self {
            Self::Trigger { trigger, .. } => EventConsumer::Trigger {
                trigger_id: trigger.trigger_id.clone(),
            },
            Self::Callback { binding, .. } => EventConsumer::CallbackBinding {
                binding_id: binding.binding_id.clone(),
            },
        }
    }
    pub(crate) fn collection(&self) -> &str {
        match self {
            Self::Trigger { trigger, .. } => &trigger.source_collection,
            Self::Callback { source, .. } => &source.source_collection,
        }
    }
    pub(crate) fn filter(&self) -> Option<&str> {
        match self {
            Self::Trigger { trigger, .. } => trigger.filter.as_deref(),
            Self::Callback { source, .. } => source.filter.as_deref(),
        }
    }
    pub(crate) fn correlation_field(&self) -> Option<&str> {
        match self {
            Self::Trigger { trigger, .. } => trigger.correlation_field.as_deref(),
            Self::Callback { source, .. } => source.correlation_field.as_deref(),
        }
    }
    pub(crate) fn timeout_secs(&self) -> Result<Option<u64>> {
        match self {
            Self::Trigger { trigger, .. } => Ok(trigger.group_timeout_secs),
            Self::Callback { source, .. } => source
                .group
                .as_ref()
                .and_then(|group| group.timeout_secs)
                .map(|n| {
                    anyhow::ensure!(n > 0, "group timeout must be positive");
                    Ok(n as u64)
                })
                .transpose(),
        }
    }
    fn minimum_count(&self) -> Result<usize> {
        let count = match self {
            Self::Trigger { trigger, .. } => trigger.group_min_count,
            Self::Callback { source, .. } => {
                let n = source
                    .group
                    .as_ref()
                    .context("callback source is not grouped")?
                    .min_count
                    .unwrap_or(1);
                anyhow::ensure!(n > 0, "minimum group count must be positive");
                usize::try_from(n)?
            }
        };
        anyhow::ensure!(
            count > 0 && count <= MAX_EVENT_TRIGGER_GROUP_DOCS,
            "minimum group count exceeds bounds"
        );
        Ok(count)
    }
    fn expected(&self) -> Result<Option<EventGroupCount>> {
        match self {
            Self::Callback { source, .. } => Ok(source
                .group
                .as_ref()
                .context("callback source is not grouped")?
                .expected_count
                .clone()),
            Self::Trigger { trigger, .. } => {
                anyhow::ensure!(
                    trigger.expected_count.is_none() || trigger.expected_count_field.is_none(),
                    "group has two expected count sources"
                );
                Ok(
                    match (trigger.expected_count, &trigger.expected_count_field) {
                        (Some(n), None) => Some(EventGroupCount::Fixed(i64::try_from(n)?)),
                        (None, Some(field)) => Some(EventGroupCount::SourceField {
                            source_field: field.clone(),
                        }),
                        _ => None,
                    },
                )
            }
        }
    }
    pub(crate) fn validate_group(&self) -> Result<()> {
        anyhow::ensure!(
            !self.owner().trim().is_empty(),
            "event delivery owner is missing"
        );
        if let Self::Callback { binding, source } = self {
            anyhow::ensure!(
                source.event_kind.as_deref().unwrap_or("created") == "created",
                "callback event source requires created events"
            );
            anyhow::ensure!(
                binding.node_did == source.node_did
                    && binding.event_source_id == source.event_source_id,
                "callback source owner/reference mismatch"
            );
        }
        let field = self
            .correlation_field()
            .context("group requires correlation field")?;
        gents_store::graphql::validate_graphql_name(field)?;
        let minimum = self.minimum_count()?;
        let expected = self.expected()?;
        anyhow::ensure!(
            expected.is_some() || self.timeout_secs()?.is_some(),
            "group requires expected count or timeout"
        );
        match expected {
            Some(EventGroupCount::Fixed(n)) => anyhow::ensure!(
                n > 0 && n <= MAX_EVENT_TRIGGER_GROUP_DOCS as i64 && minimum <= n as usize,
                "fixed expected count is outside group bounds"
            ),
            Some(EventGroupCount::SourceField { source_field }) => {
                gents_store::graphql::validate_graphql_name(&source_field)?
            }
            None => {}
        }
        Ok(())
    }
    pub(crate) fn config_key(&self) -> String {
        digest(&json!([
            self.collection(),
            self.filter(),
            self.correlation_field()
        ]))
    }
    pub(crate) fn consumer_key(&self) -> String {
        digest(&json!([self.owner(), self.consumer(), self.config_key()]))
    }
    pub(crate) fn group_key(&self, correlation: &str) -> String {
        let (kind, id) = match self.consumer() {
            EventConsumer::Trigger { trigger_id } => ("trigger", trigger_id),
            EventConsumer::CallbackBinding { binding_id } => ("callback_binding", binding_id),
        };
        digest(&json!([
            self.owner(),
            kind,
            id,
            self.config_key(),
            correlation
        ]))
    }
}
fn digest(value: &Value) -> String {
    gents_protocol::digest::sha256_hex(
        serde_json::to_vec(value).expect("JSON value is serializable"),
    )
}

pub(crate) async fn probe_document(
    access: &gents_store::config_client::ConfigAccess,
    collection: &str,
    id: &str,
    filter: Option<&str>,
) -> Result<gents_documents::event_source_cursor::SourceProbeResult> {
    anyhow::ensure!(
        access.actor_did().is_some(),
        "event selection probe requires an explicit actor identity"
    );
    access
        .transact_readonly("event.selection_probe", |txn| {
            Box::pin(async move {
                gents_documents::event_source_cursor::probe_document_in_txn(
                    txn, collection, id, filter,
                )
                .await
            })
        })
        .await
}

/// Checks admission receipts for every `(cursor, doc_id)` pair inside one
/// readonly snapshot transaction so a page scan never opens one transaction
/// per arrival.
pub(crate) async fn batch_admitted_arrivals(
    access: &gents_store::config_client::ConfigAccess,
    operation: &'static str,
    owner: &str,
    consumer: &EventConsumer,
    collection: &str,
    entries: &[(u64, &str)],
) -> Result<rapidhash::RapidHashSet<u64>> {
    use rapidhash::{HashSetExt, RapidHashSet};
    if entries.is_empty() {
        return Ok(RapidHashSet::new());
    }
    access
        .transact_readonly(operation, |txn| {
            Box::pin(async move {
                let mut admitted = RapidHashSet::with_capacity(entries.len());
                for &(cursor, doc_id) in entries {
                    if gents_documents::event_source_cursor::arrival_admitted(
                        txn, owner, consumer, collection, doc_id,
                    )
                    .await?
                    {
                        admitted.insert(cursor);
                    }
                }
                Ok(admitted)
            })
        })
        .await
}

pub(crate) struct GroupRecord {
    pub(crate) doc_id: String,
    pub(crate) state: EventGroupState,
}
const GROUP_FIELDS: &str = "group_key node_did consumer correlation consumer_config_key first_seen_at quiesced_at quiesced_reason";
fn decode_group(
    response: &Value,
    delivery: Delivery<'_>,
    correlation: &str,
) -> Result<Option<GroupRecord>> {
    let rows = gents_protocol::graphql::graphql_rows_from_response(response, "EventGroupState");
    anyhow::ensure!(rows.len() <= 1, "ambiguous durable event group");
    rows.into_iter()
        .next()
        .map(|mut row| {
            let doc_id = row
                .as_object_mut()
                .and_then(|row| row.remove("_docID"))
                .and_then(|value| value.as_str().map(str::to_owned))
                .context("group record missing physical ID")?;
            let state: EventGroupState = serde_json::from_value(row)?;
            anyhow::ensure!(
                state.node_did == delivery.owner()
                    && state.consumer == delivery.consumer()
                    && state.consumer_config_key == delivery.config_key()
                    && state.correlation == correlation
                    && state.group_key == delivery.group_key(correlation),
                "group ownership/identity mismatch"
            );
            Ok(GroupRecord { doc_id, state })
        })
        .transpose()
}
fn group_query(delivery: Delivery<'_>, correlation: &str) -> String {
    format!(
        "{{EventGroupState(filter:{{node_did:{{_eq:\"{}\"}},group_key:{{_eq:\"{}\"}}}}){{_docID {GROUP_FIELDS}}}}}",
        escape_graphql_string(delivery.owner()),
        escape_graphql_string(&delivery.group_key(correlation))
    )
}

/// The transaction's rows of `query`, which selects `_docID`, that its Agent
/// created: another author's row may name the same Node and key.
async fn own_groups_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    query: &str,
) -> Result<Value> {
    let mut response = txn.execute(query).await?;
    txn.retain_rows_owned_by_actor(&mut response, "EventGroupState")
        .await?;
    Ok(response)
}

/// Which of the group keys `keys` the Agent of `access` recorded as quiesced.
pub(crate) async fn quiesced_groups(
    access: &gents_store::config_client::ConfigAccess,
    delivery: Delivery<'_>,
    keys: &[&str],
) -> Result<rapidhash::RapidHashSet<String>> {
    use gents_protocol::document_query::{
        fields::event_group_state as fields, Filter, Query, Selection,
    };
    let query = Query::select(
        Selection::doc_id()
            .field(fields::GROUP_KEY)
            .field(fields::QUIESCED_AT),
    )
    .filter(Filter::eq(fields::NODE_DID, delivery.owner()))
    .filter(Filter::any_of(fields::GROUP_KEY, keys.iter().copied()))
    .render();
    let response = access
        .transact_readonly("event.quiesced_groups", |txn| {
            let query = &query;
            Box::pin(async move {
                let mut response = txn.run(query).await?;
                txn.retain_rows_owned_by_actor(&mut response, "EventGroupState")
                    .await?;
                Ok::<_, anyhow::Error>(response)
            })
        })
        .await?;
    Ok(
        gents_protocol::graphql::graphql_rows_from_response(&response, "EventGroupState")
            .iter()
            .filter(|row| row["quiesced_at"].as_str().is_some())
            .filter_map(|row| row["group_key"].as_str().map(str::to_owned))
            .collect(),
    )
}

pub(crate) async fn load_or_create_group(
    access: &gents_store::config_client::ConfigAccess,
    delivery: Delivery<'_>,
    correlation: &str,
) -> Result<GroupRecord> {
    delivery.validate_group()?;
    anyhow::ensure!(
        !correlation.trim().is_empty(),
        "group correlation is missing"
    );
    anyhow::ensure!(
        access.actor_did().as_deref() == delivery.actor()?.as_ref().map(identity::Did::as_str),
        "event group actor mismatch"
    );
    access.transact_write("event.group_clock",|txn| Box::pin(async move {
        let query=group_query(delivery,correlation);
        if let Some(row)=decode_group(&own_groups_in_txn(txn,&query).await?,delivery,correlation)? {return Ok(row);}
        let actor = delivery.actor()?.context("event group Agent is missing")?;
        anyhow::ensure!(txn.actor_did() == Some(actor.as_str()), "event group actor mismatch");
        let (parent, _) = gents_documents::read_desired_state_record_in_txn(
            txn, gents_store::collection::Collection::Agent, delivery.owner(), actor.as_str(),
        ).await?.context("event group Agent is unavailable")?;
        let state=EventGroupState {group_key:delivery.group_key(correlation),node_did:delivery.owner().into(),consumer:delivery.consumer(),correlation:correlation.into(),consumer_config_key:delivery.config_key(),first_seen_at:Utc::now().to_rfc3339_opts(SecondsFormat::Millis,true),quiesced_at:None,quiesced_reason:None};
        let mut input = serde_json::to_value(state)?;
        input["_agentID"] = parent.into();
        txn.execute_with_variables("mutation($input:EventGroupStateMutationInputArg!){create_EventGroupState(input:$input){_docID}}",&json!({"input":input})).await?;
        decode_group(&own_groups_in_txn(txn,&query).await?,delivery,correlation)?.context("created event group disappeared")
    })).await
}

/// A group's durable clock. Quiescence is stamped once and never moves the
/// first-seen stamp, so the timeout always runs from the durable first-seen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct GroupClock<T> {
    pub(crate) first_seen: T,
    pub(crate) quiesced_at: Option<T>,
}

impl<T> GroupClock<T> {
    pub(crate) fn quiesce(self, now: T) -> Self {
        Self {
            first_seen: self.first_seen,
            quiesced_at: self.quiesced_at.or(Some(now)),
        }
    }
}

impl GroupClock<DateTime<Utc>> {
    pub(crate) fn elapsed(&self, now: DateTime<Utc>, timeout: std::time::Duration) -> bool {
        now.signed_duration_since(self.first_seen)
            .to_std()
            .is_ok_and(|elapsed| elapsed >= timeout)
    }
}

pub(crate) async fn quiesce_group(
    access: &gents_store::config_client::ConfigAccess,
    record: &GroupRecord,
    reason: &str,
) -> Result<()> {
    let clock = GroupClock {
        first_seen: record.state.first_seen_at.as_str(),
        quiesced_at: record.state.quiesced_at.as_deref(),
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let quiesced = clock.quiesce(now.as_str());
    let Some(quiesced_at) = quiesced.quiesced_at.filter(|_| quiesced != clock) else {
        return Ok(());
    };
    use gents_protocol::document_query::{
        fields::event_group_state as fields, Filter, Input, Update,
    };
    Ok(access
        .transact_write("event.quiesce_group", |txn| {
            Box::pin(async move {
                let rendered = Update::matching(
                    Filter::eq(fields::DOC_ID, &record.doc_id)
                        .and(Filter::eq(fields::NODE_DID, &record.state.node_did)),
                    Input::new()
                        .set(fields::QUIESCED_AT, quiesced_at)
                        .set(fields::QUIESCED_REASON, reason),
                )
                .render();
                txn.run(&rendered).await.map(|_| ())
            })
        })
        .await?)
}

pub(crate) enum GroupOutcome {
    Empty,
    Pending {
        first_seen: DateTime<Utc>,
        dormant: bool,
    },
    Quiesced,
    Ready {
        state_doc_id: String,
        first_seen: DateTime<Utc>,
        docs: Vec<Value>,
        complete: bool,
    },
}

pub(crate) async fn evaluate_group(
    node: &std::sync::Arc<defra_node::Node>,
    cache: &SourceSchemaCache,
    access: &gents_store::config_client::ConfigAccess,
    delivery: Delivery<'_>,
    correlation: &str,
) -> Result<GroupOutcome> {
    delivery.validate_group()?;
    gents_store::graphql::validate_collection_identifier(delivery.collection())?;
    let fields = cache.fields_for(delivery.collection(), node).await?;
    let filter = gents_store::graphql::selection_filter(
        delivery.filter(),
        Some((
            delivery
                .correlation_field()
                .context("group correlation field missing")?,
            correlation,
        )),
    )?;
    let query = format!(
        "{{{}(filter:{filter},order:{{_docID:ASC}},limit:{}){{_docID {}}}}}",
        delivery.collection(),
        MAX_EVENT_TRIGGER_GROUP_DOCS + 1,
        fields.join(" ")
    );
    anyhow::ensure!(
        access.actor_did().as_deref() == delivery.actor()?.as_ref().map(identity::Did::as_str),
        "event group actor mismatch"
    );
    let response = access
        .transact_readonly("event.group_membership_query", |txn| {
            let query = &query;
            Box::pin(async move { txn.execute_local_response(query).await })
        })
        .await?;
    let docs = gents_store::graphql::rows::<Value>(&response, delivery.collection())?;
    if docs.is_empty() {
        return Ok(GroupOutcome::Empty);
    }
    let record = load_or_create_group(access, delivery, correlation).await?;
    if record.state.quiesced_at.is_some() {
        return Ok(GroupOutcome::Quiesced);
    }
    let expected = expected_count(delivery, &docs);
    let reason = match &expected {
        Err(error) => Some(format!("invalid expected cardinality: {error}")),
        Ok(expected)
            if docs.len() > MAX_EVENT_TRIGGER_GROUP_DOCS
                || expected.is_some_and(|n| docs.len() > n) =>
        {
            Some("group exceeds expected count or hard document cap".into())
        }
        _ => None,
    };
    if let Some(reason) = reason {
        quiesce_group(access, &record, &reason).await?;
        return Ok(GroupOutcome::Quiesced);
    }
    let expected = expected?;
    let minimum = delivery.minimum_count()?;
    if expected.is_some_and(|n| minimum > n) {
        quiesce_group(
            access,
            &record,
            "minimum count exceeds dynamic expected count",
        )
        .await?;
        return Ok(GroupOutcome::Quiesced);
    }
    let first_seen = DateTime::parse_from_rfc3339(&record.state.first_seen_at)?.with_timezone(&Utc);
    let clock = GroupClock {
        first_seen,
        quiesced_at: None,
    };
    let timed_out = delivery
        .timeout_secs()?
        .is_some_and(|seconds| clock.elapsed(Utc::now(), std::time::Duration::from_secs(seconds)));
    if !group_candidate_eligible(docs.len(), expected, minimum, timed_out, true) {
        return Ok(GroupOutcome::Pending {
            first_seen,
            dormant: timed_out && docs.len() < minimum,
        });
    }
    let complete = expected == Some(docs.len());
    Ok(GroupOutcome::Ready {
        state_doc_id: record.doc_id,
        first_seen,
        docs,
        complete,
    })
}
fn expected_count(delivery: Delivery<'_>, docs: &[Value]) -> Result<Option<usize>> {
    expected_group_count(delivery.expected()?.as_ref(), docs)
}

pub fn expected_group_count(
    expected: Option<&EventGroupCount>,
    docs: &[Value],
) -> Result<Option<usize>> {
    let Some(expected) = expected else {
        return Ok(None);
    };
    match expected {
        EventGroupCount::Fixed(count) => Ok(Some(usize::try_from(*count)?)),
        EventGroupCount::SourceField { source_field } => {
            let mut resolved = None;
            for doc in docs {
                let value = doc
                    .get(source_field)
                    .context("group member missing expected-count field")?;
                let n = gents_store::graphql::canonical_positive_count(
                    value,
                    MAX_EVENT_TRIGGER_GROUP_DOCS,
                )
                .context("expected count must be a canonical positive bounded integer")?;
                anyhow::ensure!(
                    resolved.is_none_or(|prior| prior == n),
                    "group members disagree on expected count"
                );
                resolved = Some(n);
            }
            Ok(resolved)
        }
    }
}

pub(crate) async fn group_correlation_page(
    access: &gents_store::config_client::ConfigAccess,
    delivery: Delivery<'_>,
    cursor: Option<&str>,
) -> Result<(Vec<String>, Option<String>, bool)> {
    delivery.validate_group()?;
    anyhow::ensure!(
        access.actor_did().as_deref() == delivery.actor()?.as_ref().map(identity::Did::as_str),
        "event group actor mismatch"
    );
    let field = delivery
        .correlation_field()
        .context("group correlation field missing")?;
    gents_store::graphql::validate_collection_identifier(delivery.collection())?;
    let filter = gents_store::graphql::selection_filter(delivery.filter(), None)?;
    let after = gents_store::graphql::cursor_after_arg(cursor);
    let response = access
        .execute(&format!(
            "{{_cursor{{{}(first:{GROUP_RECOVERY_PAGE_SIZE}{after},filter:{filter},order:[{{_docID:ASC}}]){{_docID {field}}} _pageInfo{{hasNext endCursor}}}}}}",
            delivery.collection()
        ))
        .await?;
    let (rows, next) = gents_store::graphql::cursor_page_data::<Value>(
        response.get("data"),
        delivery.collection(),
    )?;
    anyhow::ensure!(
        next.is_none() || next.as_deref() != cursor,
        "event group recovery cursor did not advance"
    );
    let complete = next.is_none();
    let correlations = rows
        .iter()
        .filter_map(|row| row.get(field).and_then(Value::as_str))
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    Ok((correlations, next, complete))
}

pub(crate) fn group_candidate_eligible(
    actual_count: usize,
    expected_count: Option<usize>,
    minimum_count: usize,
    timed_out: bool,
    well_formed: bool,
) -> bool {
    well_formed
        && actual_count > 0
        && actual_count <= gents_documents::automation::MAX_EVENT_TRIGGER_GROUP_DOCS
        && match expected_count {
            Some(expected) => {
                expected > 0
                    && expected <= gents_documents::automation::MAX_EVENT_TRIGGER_GROUP_DOCS
                    && actual_count <= expected
                    && (actual_count == expected || (timed_out && minimum_count <= actual_count))
            }
            None => timed_out && minimum_count <= actual_count,
        }
}

pub(crate) fn request_matches_fire_key(owner: &str, request_id: &str, fire_key: &str) -> bool {
    request_id == fire_key
        || gents_observe::goal::task_goal_fire_key(request_id, owner) == Some(fire_key)
}

pub(crate) fn is_group_fire_key(key: &str) -> bool {
    key.starts_with("11:event-group:")
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_lean_vocab::families::event_group_clock_scenario as family;

    fn config(owner: &str) -> (CallbackBinding, EventSource) {
        let binding = serde_json::from_value(json!({"node_did":owner,"binding_id":"same-id","agent_did":"did:key:zFixture","callback_id":"callback","event_source_id":"source","input_fields":["value"]})).unwrap();
        let source = serde_json::from_value(json!({"node_did":owner,"event_source_id":"source","source_collection":"GroupMember","correlation_field":"batch","group":{"expected_count":{"source_field":"expected"},"timeout_secs":1}})).unwrap();
        (binding, source)
    }

    #[test]
    fn consumer_owner_and_membership_separate_group_identity() {
        let (binding, source) = config("owner-a");
        let delivery = Delivery::Callback {
            binding: &binding,
            source: &source,
        };
        let initial = delivery.group_key("batch-a");
        let (other, other_source) = config("owner-b");
        assert_ne!(
            initial,
            Delivery::Callback {
                binding: &other,
                source: &other_source
            }
            .group_key("batch-a")
        );
        let mut changed = source.clone();
        changed.group.as_mut().unwrap().timeout_secs = Some(100);
        assert_eq!(
            initial,
            Delivery::Callback {
                binding: &binding,
                source: &changed
            }
            .group_key("batch-a")
        );
        changed.filter = Some("{value:{_eq:\"included\"}}".into());
        assert_ne!(
            initial,
            Delivery::Callback {
                binding: &binding,
                source: &changed
            }
            .group_key("batch-a")
        );
        let trigger = gents_documents::automation::ResolvedEventTrigger {
            event_source_id: "source".into(),
            event_source_doc_id: "source-doc".into(),
            task_doc_id: "task-doc".into(),
            session_id_template: None,
            create_session: false,
            max_fires_per_hour: gents_documents::DEFAULT_MAX_FIRES_PER_HOUR,
            trigger_doc_id: "physical".into(),
            trigger_id: binding.binding_id.clone(),
            task: gents_documents::automation::ResolvedTask {
                emit_outcome: false,
                task_id: "task".into(),
                name: None,
                agent_did: "behavior".into(),
                prompt_template: String::new(),
                goal_objective_template: None,
                goal_token_budget: None,
                goal_max_infrastructure_retries: None,
                output_schema_ref: None,
                hooks: Default::default(),
                command: None,
            },
            source_collection: source.source_collection.clone(),
            event_kind: "created".into(),
            filter: None,
            concurrency: gents_documents::ConcurrencyMode::Parallel,
            fire_mode: gents_documents::automation::EventTriggerFireMode::PerGroup,
            correlation_field: source.correlation_field.clone(),
            expected_count: None,
            expected_count_field: Some("expected".into()),
            group_timeout_secs: Some(1),
            group_min_count: 1,
            workspace_authority: None,
        };
        assert_ne!(
            initial,
            Delivery::Trigger {
                node_did: "owner-a",
                trigger: &trigger
            }
            .group_key("batch-a")
        );
    }

    #[test]
    fn dynamic_count_disagreement_and_foreign_source_reject() {
        let (binding, mut source) = config("owner-a");
        let delivery = Delivery::Callback {
            binding: &binding,
            source: &source,
        };
        assert_eq!(
            expected_count(delivery, &[json!({"expected":2}), json!({"expected":2})]).unwrap(),
            Some(2)
        );
        assert!(expected_count(delivery, &[json!({"expected":2}), json!({"expected":3})]).is_err());
        assert!(expected_count(delivery, &[json!({"expected":0})]).is_err());
        source.node_did = "owner-b".into();
        assert!(Delivery::Callback {
            binding: &binding,
            source: &source
        }
        .validate_group()
        .is_err());
    }

    #[test]
    fn group_clock_quiesces_once_from_the_durable_first_seen() {
        let at = |seconds: u64| {
            DateTime::<Utc>::from_timestamp(i64::try_from(seconds).unwrap(), 0).unwrap()
        };
        let seconds = |stamp: DateTime<Utc>| u64::try_from(stamp.timestamp()).unwrap();
        gents_lean_vocab::families::event_delivery_group_clock::replay(|input| {
            let before = GroupClock {
                first_seen: at(input.first_seen),
                quiesced_at: input.quiesced_at.map(at),
            };
            let after = before.quiesce(at(input.now));
            let timeout = std::time::Duration::from_secs(input.timeout);
            gents_lean_vocab::families::event_delivery_group_clock::ClockOutput {
                first_seen_after: seconds(after.first_seen),
                quiesced_at_after: after.quiesced_at.map(seconds),
                quiesced_at_again: after.quiesce(at(input.now + 1)).quiesced_at.map(seconds),
                elapsed_before: before.elapsed(at(input.now), timeout),
                elapsed_after: after.elapsed(at(input.now), timeout),
            }
        });
    }

    #[nuclei::test]
    async fn event_group_clock_matches_the_lean_model() {
        for case in family::cases::<String, String>() {
            let observed = shared_clock_observation(&case.input.members).await;
            case.check(observed);
        }
    }

    async fn shared_clock_observation(members: &[i64]) -> family::ClockObservation<String, String> {
        use gents_store::identity::NodeIdentity as _;
        let home = tempfile::tempdir().unwrap();
        let root =
            gents_store::identity::KeyIdentity::load_or_create(home.path().join("node.key"), None)
                .unwrap();
        let binding_identity = gents_store::identity::provision_agent_identity(&root).unwrap();
        let agent =
            gents_store::identity::resolve_agent_identity(&root, &binding_identity).unwrap();
        let other_binding = gents_store::identity::provision_agent_identity(&root).unwrap();
        let other_agent =
            gents_store::identity::resolve_agent_identity(&root, &other_binding).unwrap();
        let node = std::sync::Arc::new(
            defra_node::Node::builder()
                .with_node_identity_did(root.did())
                .build()
                .await
                .unwrap(),
        );
        let access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            agent.did().parse().unwrap(),
            agent.as_ref(),
        )
        .unwrap();
        let owner_access = gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(root.did()).unwrap(),
        );
        let other_access = gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            identity::Did::new(other_agent.did()).unwrap(),
            other_agent.as_ref(),
        )
        .unwrap();
        let context =
            defra_core::RequestContext::default().with_identity(Some(root.did().to_owned()));
        node.add_dac_policy_with_counter_as(
            &context,
            gents_protocol::schemas::AGENT_OWNERSHIP_POLICY,
            0,
        )
        .await
        .unwrap();
        for schema in [
            gents_protocol::schemas::NODE,
            gents_protocol::schemas::AGENT,
        ] {
            owner_access
                .add_collection(
                    &gents_protocol::schemas::HomePolicyIds::node_store().render(schema),
                )
                .await
                .unwrap();
        }
        for (owner, identity, nonce) in [
            (root.did(), agent.did(), &binding_identity.creation_nonce),
            ("owner-b", other_agent.did(), &other_binding.creation_nonce),
        ] {
            let created = owner_access.write("test.event_group.agent", &format!("mutation {{create_Agent(input:{{node_did:\"{}\",agent_did:\"{}\",creation_nonce:\"{}\",inference_profile_id:\"{}\"}}){{_docID}}}}", escape_graphql_string(owner), escape_graphql_string(identity), escape_graphql_string(nonce), escape_graphql_string(&format!("{identity}:inference")))).await.unwrap();
            let doc = gents_store::graphql::created_doc_id(&created, "Agent").unwrap();
            owner_access
                .add_actor_relationship(
                    "Agent",
                    &doc,
                    "executor",
                    &identity::Did::new(identity).unwrap(),
                )
                .await
                .unwrap();
        }
        node.add_collection(
            &gents_protocol::schemas::HomePolicyIds::node_store()
                .render(gents_protocol::schemas::EVENT_GROUP_STATE),
        )
        .await
        .unwrap();
        node.add_collection("type GroupMember { batch:String expected:Int value:String }")
            .await
            .unwrap();
        let (mut binding, mut source) = config(root.did());
        binding.agent_did = agent.did().to_owned();
        source.group.as_mut().unwrap().timeout_secs = Some(3600);
        let delivery = Delivery::Callback {
            binding: &binding,
            source: &source,
        };
        let mut restart_same_record = false;
        let mut outcomes = Vec::new();
        for (index, expected) in members.iter().enumerate() {
            let response = node
                .execute(&format!(
                    "mutation {{create_GroupMember(input:{{batch:\"one\",expected:{expected},value:\"member-{index}\"}}){{_docID}}}}"
                ))
                .await;
            assert!(!response.has_errors(), "{:?}", response.errors);
            if index == 0 {
                let first = load_or_create_group(&access, delivery, "one")
                    .await
                    .unwrap();
                let restarted = load_or_create_group(&access, delivery, "one")
                    .await
                    .unwrap();
                restart_same_record = first.doc_id == restarted.doc_id
                    && first.state.first_seen_at == restarted.state.first_seen_at;
            }
            let outcome = evaluate_group(
                &node,
                &SourceSchemaCache::default(),
                &access,
                delivery,
                "one",
            )
            .await
            .unwrap();
            outcomes.push(outcome_name(&outcome));
        }
        let stored = load_or_create_group(&access, delivery, "one")
            .await
            .unwrap();
        let (mut other, other_source) = config("owner-b");
        other.agent_did = other_agent.did().to_owned();
        let independent = load_or_create_group(
            &other_access,
            Delivery::Callback {
                binding: &other,
                source: &other_source,
            },
            "one",
        )
        .await
        .unwrap();
        node.shutdown().await.expect("node shutdown");
        family::ClockObservation {
            restart_same_record,
            outcomes,
            recorded_reason: stored
                .state
                .quiesced_reason
                .as_deref()
                .map(recorded_reason_name),
            independent_fresh: independent.doc_id != stored.doc_id
                && independent.state.quiesced_at.is_none(),
        }
    }

    fn outcome_name(outcome: &GroupOutcome) -> String {
        match outcome {
            GroupOutcome::Empty => "empty",
            GroupOutcome::Pending { .. } => "pending",
            GroupOutcome::Quiesced => "quiesced",
            GroupOutcome::Ready { .. } => "ready",
        }
        .to_owned()
    }

    fn recorded_reason_name(reason: &str) -> String {
        let name = if reason.contains("disagree") {
            "disagree"
        } else if reason.contains("exceeds") {
            "exceeded"
        } else if reason.contains("invalid expected cardinality") {
            "invalid"
        } else {
            "unrecognized"
        };
        name.to_owned()
    }
}
