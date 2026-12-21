//! Read-only trace of one Trigger from source document to request. Each fact
//! comes from the owner that decides it; this module only orders the facts and
//! names the first one that stopped delivery.

use anyhow::{Context, Result};
use gents_protocol::event_delivery::EventConsumer;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::trigger_delivery::FireIdentity;
use serde::Serialize;
use serde_json::{json, Value};

use super::{
    decode_desired_state_document, event_source_cursor, read_desired_state_record_in_txn,
    read_desired_state_typed_scoped_in_txn, Agent, EventSource, Task, Trigger, TriggerSource,
    BUDGET_EXHAUSTED_STATUS,
};
use gents_store::collection::Collection;
use gents_store::config_client::ConfigApplyTxn;
use gents_store::graphql::{
    escape_graphql_string, selection_filter, validate_collection_identifier,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    Passed,
    Failed,
    NotChecked,
}

#[derive(Debug, Clone, Serialize)]
pub struct ExplainStep {
    pub name: &'static str,
    pub status: StepStatus,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct TriggerExplanation {
    pub answer: String,
    pub how_to_proceed: String,
    pub metadata: Value,
}

#[derive(Default)]
struct Trace {
    steps: Vec<ExplainStep>,
    failure: Option<(String, String)>,
}

impl Trace {
    fn passed(&mut self, name: &'static str, detail: impl Into<String>) {
        self.push(name, StepStatus::Passed, detail.into());
    }

    fn not_checked(&mut self, name: &'static str, detail: impl Into<String>) {
        self.push(name, StepStatus::NotChecked, detail.into());
    }

    fn failed(&mut self, name: &'static str, detail: impl Into<String>, how: impl Into<String>) {
        let detail = detail.into();
        self.failure
            .get_or_insert_with(|| (format!("{name}: {detail}"), how.into()));
        self.push(name, StepStatus::Failed, detail);
    }

    fn push(&mut self, name: &'static str, status: StepStatus, detail: String) {
        self.steps.push(ExplainStep {
            name,
            status,
            detail,
        });
    }

    fn finish(self, delivered: String, next: &str, metadata: Value) -> TriggerExplanation {
        let (answer, how_to_proceed) = self.failure.unwrap_or_else(|| (delivered, next.to_owned()));
        let mut metadata = metadata;
        metadata["steps"] = json!(self.steps);
        TriggerExplanation {
            answer,
            how_to_proceed,
            metadata,
        }
    }
}

fn first_row(response: &Value, collection: &str) -> Result<Option<Value>> {
    Ok(response["data"][collection]
        .as_array()
        .with_context(|| format!("{collection} query omitted rows"))?
        .first()
        .cloned())
}

fn text(value: &Value, field: &str) -> Option<String> {
    value[field].as_str().map(str::to_owned)
}

enum FilterEvaluation {
    Matched,
    DidNotMatch,
    Failed(String),
}

async fn evaluate_source_filter(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    filter: &str,
    doc_id: &str,
) -> Result<FilterEvaluation> {
    let combined = match selection_filter(Some(filter), Some(("_docID", doc_id))) {
        Ok(combined) => combined,
        Err(error) => return Ok(FilterEvaluation::Failed(error.to_string())),
    };
    let response = match txn
        .execute(&format!(
            "{{ {collection}(filter: {combined}, limit: 1) {{ _docID }} }}"
        ))
        .await
    {
        Ok(response) => response,
        Err(error) if error.is_transaction_conflict() => return Err(error.into()),
        Err(error) => return Ok(FilterEvaluation::Failed(error.to_string())),
    };
    Ok(if first_row(&response, collection)?.is_some() {
        FilterEvaluation::Matched
    } else {
        FilterEvaluation::DidNotMatch
    })
}

async fn source_exists(txn: &ConfigApplyTxn<'_>, collection: &str, doc_id: &str) -> Result<bool> {
    let filter = selection_filter(None, Some(("_docID", doc_id)))?;
    let response = txn
        .execute(&format!(
            "{{ {collection}(filter: {filter}, limit: 1) {{ _docID }} }}"
        ))
        .await?;
    Ok(first_row(&response, collection)?.is_some())
}

struct CursorFacts {
    after: u64,
    head: u64,
    earliest_arrival: Option<u64>,
    latest_arrival: Option<u64>,
}

async fn cursor_facts(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
    collection: &str,
    doc_id: Option<&str>,
) -> Result<Option<CursorFacts>> {
    let consumer = EventConsumer::Trigger {
        trigger_id: trigger_id.to_owned(),
    };
    let Some(record) =
        event_source_cursor::load_for_source(txn, owner, &consumer, collection).await?
    else {
        return Ok(None);
    };
    let parse = |value: &Value, what: &str| -> Result<u64> {
        value
            .as_str()
            .with_context(|| format!("arrival journal omitted {what}"))?
            .parse()
            .with_context(|| format!("arrival journal {what} is not a position"))
    };
    let escaped_collection = escape_graphql_string(collection);
    let (head, earliest_arrival, latest_arrival) = match doc_id {
        None => {
            let response = txn
                .execute(&format!(
                    "{{ _documentArrivals(collection: \"{escaped_collection}\", after: \"0\", limit: 1) {{ head }} }}",
                ))
                .await?;
            let page = &response["data"]["_documentArrivals"];
            (parse(&page["head"], "head")?, None, None)
        }
        Some(id) => {
            let escaped_doc_id = escape_graphql_string(id);
            let mut cursor = "0".to_owned();
            let mut earliest: Option<u64> = None;
            let mut latest: Option<u64> = None;
            let head = loop {
                let response = txn
                    .execute(&format!(
                        "{{ _documentArrivals(collection: \"{escaped_collection}\", after: \"{}\", limit: 256, docID: [\"{escaped_doc_id}\"]) {{ head next entries {{ cursor docID }} }} }}",
                        escape_graphql_string(&cursor),
                    ))
                    .await?;
                let page = &response["data"]["_documentArrivals"];
                let head = parse(&page["head"], "head")?;
                let entries = page["entries"]
                    .as_array()
                    .context("arrival journal omitted entries")?;
                for entry in entries {
                    let position = parse(&entry["cursor"], "cursor")?;
                    earliest = Some(earliest.map_or(position, |current| current.min(position)));
                    latest = Some(latest.map_or(position, |current| current.max(position)));
                }
                let next = page["next"]
                    .as_str()
                    .context("arrival journal omitted next cursor")?;
                let head_str = page["head"]
                    .as_str()
                    .context("arrival journal omitted head")?;
                if next == head_str || entries.is_empty() {
                    break head;
                }
                anyhow::ensure!(next != cursor, "arrival cursor did not advance");
                cursor = next.to_owned();
            };
            (head, earliest, latest)
        }
    };
    Ok(Some(CursorFacts {
        after: record
            .cursor
            .after
            .parse()
            .context("arrival cursor is not a position")?,
        head,
        earliest_arrival,
        latest_arrival,
    }))
}

struct Observation {
    last_status: Option<String>,
    last_error: Option<String>,
    last_doc: Option<String>,
    fire_count: i64,
}

async fn load_observation(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    trigger_id: &str,
) -> Result<Observation> {
    let response = txn
        .execute(&format!(
            "{{ Trigger(filter: {{node_did: {{_eq: \"{}\"}}, trigger_id: {{_eq: \"{}\"}}}}) {{ tenant_id last_status last_error last_fired_source_doc_id fire_count }} }}",
            escape_graphql_string(owner),
            escape_graphql_string(trigger_id),
        ))
        .await?;
    let row = response["data"]["Trigger"]
        .as_array()
        .context("Trigger query omitted rows")?
        .iter()
        .find(|row| {
            row.get("tenant_id")
                .and_then(Value::as_str)
                .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID)
                == tenant_id
        })
        .cloned()
        .unwrap_or(Value::Null);
    Ok(Observation {
        last_status: text(&row, "last_status"),
        last_error: text(&row, "last_error"),
        last_doc: text(&row, "last_fired_source_doc_id"),
        fire_count: row["fire_count"].as_i64().unwrap_or(0),
    })
}

/// Traces `doc_id` through `trigger`; without a document, the most recent
/// source document the runtime attempted stands in, and with neither, only
/// configuration and the cursor are checked.
pub async fn explain_trigger_in_txn(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
    requested_doc: Option<&str>,
) -> Result<TriggerExplanation> {
    let mut trace = Trace::default();
    let Some((_, raw_trigger)) =
        read_desired_state_record_in_txn(txn, Collection::Trigger, owner, trigger_id).await?
    else {
        trace.failed(
            "trigger",
            format!("no Trigger {trigger_id} on this node"),
            "List triggers with [\"trigger\",\"list\"] and retry with an existing ID.",
        );
        return Ok(trace.finish(String::new(), "", json!({"trigger_id": trigger_id})));
    };
    let trigger_tenant = raw_trigger
        .get("tenant_id")
        .and_then(Value::as_str)
        .unwrap_or(gents_store::identity::DEFAULT_TENANT_ID);
    let trigger: Trigger = decode_desired_state_document(&raw_trigger)
        .with_context(|| format!("decoding Trigger {trigger_id:?}"))?;
    let scoped_trigger_id =
        gents_protocol::trigger_delivery::scoped_automation_key(trigger_tenant, trigger_id);
    let observation = load_observation(txn, owner, trigger_tenant, trigger_id).await?;
    if trigger.enabled {
        trace.passed("trigger", "enabled");
    } else if observation.last_status.as_deref() == Some(BUDGET_EXHAUSTED_STATUS) {
        trace.failed(
            "trigger",
            format!(
                "stopped by its fire budget: {}",
                observation.last_error.as_deref().unwrap_or("no reason recorded")
            ),
            "Fix what writes to the event-source collection (check whether the Task's own agent writes it), then raise max_fires_per_hour or wait for the hour to pass, and update the Trigger with enabled: true.",
        );
    } else {
        trace.failed(
            "trigger",
            "disabled",
            "Update the Trigger with enabled: true when it should run again.",
        );
    }
    match read_desired_state_typed_scoped_in_txn::<Task>(
        txn,
        Collection::Task,
        owner,
        trigger_tenant,
        &trigger.task_id,
    )
    .await?
    {
        None => trace.failed(
            "task",
            format!("Task {} does not exist", trigger.task_id),
            "Create the Task or point the Trigger at an existing one.",
        ),
        Some(task) if !task.enabled => trace.failed(
            "task",
            format!("Task {} is disabled", trigger.task_id),
            "Update the Task with enabled: true.",
        ),
        Some(task) if task.command.is_some() => trace.passed(
            "task",
            format!(
                "Task {} is enabled and runs a command on this node",
                trigger.task_id
            ),
        ),
        Some(task) => {
            match read_desired_state_typed_scoped_in_txn::<Agent>(
                txn,
                Collection::Agent,
                owner,
                trigger_tenant,
                &task.agent_did,
            )
            .await?
            {
                None => trace.failed(
                    "task",
                    format!("Task agent {} does not exist", task.agent_did),
                    "Create the Task's agent or recreate the Task for an existing agent.",
                ),
                Some(agent) if !agent.enabled => trace.failed(
                    "task",
                    format!("Task agent {} is disabled", task.agent_did),
                    "Enable the agent or recreate the Task for an enabled agent.",
                ),
                Some(_) => trace.passed(
                    "task",
                    format!("Task {} and its agent are enabled", trigger.task_id),
                ),
            }
        }
    }

    let (source, collection) = match &trigger.source {
        TriggerSource::Schedule { schedule_id } => {
            for step in ["source_document", "filter", "cursor", "fire"] {
                trace.not_checked(
                    step,
                    format!("schedule source {schedule_id}; no source document"),
                );
            }
            (None, None)
        }
        TriggerSource::Event { event_source_id } => {
            match read_desired_state_typed_scoped_in_txn::<EventSource>(
                txn,
                Collection::EventSource,
                owner,
                trigger_tenant,
                event_source_id,
            )
            .await?
            {
                Some(source) => {
                    validate_collection_identifier(&source.source_collection)?;
                    let collection = source.source_collection.clone();
                    (Some(source), Some(collection))
                }
                None => {
                    trace.failed(
                        "source_document",
                        format!("EventSource {event_source_id} does not exist"),
                        "Create the EventSource or point the Trigger at an existing one.",
                    );
                    (None, None)
                }
            }
        }
    };

    let doc_id = requested_doc
        .map(str::to_owned)
        .or_else(|| observation.last_doc.clone());
    let cursor = match &collection {
        Some(collection) => {
            cursor_facts(
                txn,
                owner,
                &scoped_trigger_id,
                collection,
                doc_id.as_deref(),
            )
            .await?
        }
        None => None,
    };
    let grouped = source.as_ref().is_some_and(|source| source.group.is_some());
    let mut filter_passed = false;
    if let (Some(source), Some(collection)) = (&source, &collection) {
        match &doc_id {
            None => {
                let detail = "no source document given and none attempted yet";
                trace.not_checked("source_document", detail);
                match source.filter.as_deref() {
                    Some(filter) => match selection_filter(Some(filter), None) {
                        Ok(_) => trace.not_checked("filter", detail),
                        Err(error) => trace.failed(
                            "filter",
                            format!("event source filter {filter:?} is invalid: {error}"),
                            "Fix the EventSource filter syntax or field names with `event-source update` (use unquoted GraphQL filter keys such as `{status: {_eq: \"open\"}}`).",
                        ),
                    },
                    None => trace.not_checked("filter", detail),
                }
            }
            Some(id) if !source_exists(txn, collection, id).await? => {
                trace.failed(
                    "source_document",
                    format!("document {id} is not in {collection} on this node"),
                    "Check the document ID and collection; a document that has not replicated here cannot fire.",
                );
                trace.not_checked("filter", "no source document to match");
            }
            Some(id) => {
                trace.passed(
                    "source_document",
                    format!("{collection} document {id} exists"),
                );
                match source.filter.as_deref() {
                    None => {
                        filter_passed = true;
                        trace.passed("filter", "the event source has no filter");
                    }
                    Some(filter) => match evaluate_source_filter(txn, collection, filter, id).await?
                    {
                        FilterEvaluation::Matched => {
                            filter_passed = true;
                            trace.passed("filter", format!("document matched {filter}"));
                        }
                        FilterEvaluation::DidNotMatch => trace.failed(
                            "filter",
                            format!("document does not match {filter}"),
                            "Correct the event source filter or the document fields it tests.",
                        ),
                        FilterEvaluation::Failed(error) => trace.failed(
                            "filter",
                            format!("event source filter {filter:?} failed to evaluate: {error}"),
                            "Fix the EventSource filter syntax or field names with `event-source update` (use unquoted GraphQL filter keys such as `{status: {_eq: \"open\"}}`).",
                        ),
                    },
                }
            }
        }
    }
    if grouped {
        for step in ["cursor", "fire"] {
            trace.not_checked(
                step,
                "per-group triggers fire per correlation group, not per arrival",
            );
        }
    } else if source.is_some() {
        match &cursor {
            None => trace.failed(
                "cursor",
                "no arrival cursor for this Trigger",
                "A running runtime seeds the cursor when the Trigger registers; start the runtime or recreate the Trigger.",
            ),
            Some(facts) => match (facts.latest_arrival, doc_id.as_deref()) {
                (Some(latest), Some(_)) if latest > facts.after => {
                    let detail = match facts.earliest_arrival {
                        Some(earliest) if earliest != latest => format!(
                            "document latest arrived at {latest} (earliest {earliest}), ahead of cursor {} (journal head {})",
                            facts.after, facts.head
                        ),
                        _ => format!(
                            "document arrived at {latest}, ahead of cursor {} (journal head {})",
                            facts.after, facts.head
                        ),
                    };
                    trace.failed(
                        "cursor",
                        detail,
                        "Delivery has not reached it. Confirm the runtime is running; an earlier arrival may be parked, see last_error.",
                    );
                }
                (Some(latest), _) => {
                    let detail = match facts.earliest_arrival {
                        Some(earliest) if earliest != latest => format!(
                            "cursor {} is at or past latest arrival {latest} (earliest {earliest}, journal head {})",
                            facts.after, facts.head
                        ),
                        _ => format!(
                            "cursor {} is at or past arrival {latest} (journal head {})",
                            facts.after, facts.head
                        ),
                    };
                    trace.passed("cursor", detail);
                }
                (None, Some(id)) => trace.failed(
                    "cursor",
                    format!(
                        "document {id} has no arrival in the journal (cursor {}, head {})",
                        facts.after, facts.head
                    ),
                    "Only documents created after the Trigger registered arrive; a replicated document appears once it syncs.",
                ),
                (None, None) => trace.passed(
                    "cursor",
                    format!("cursor {} of journal head {}", facts.after, facts.head),
                ),
            },
        }
    }

    let fire_scope = match (&collection, &doc_id, grouped) {
        (Some(collection), Some(id), false) => Some(FireIdentity {
            owner_did: owner.to_owned(),
            trigger_id: scoped_trigger_id,
            source_collection: collection.clone(),
            source_doc_id: id.clone(),
        }),
        _ => None,
    };
    let (mut fire_key, mut request_id, mut session_id) = (None, None, None);
    let attempted_this_doc =
        doc_id.as_ref().is_some() && observation.last_doc.as_ref() == doc_id.as_ref();
    let cursor_at_or_past_latest = cursor.as_ref().is_some_and(|facts| {
        facts
            .latest_arrival
            .is_some_and(|latest| facts.after >= latest)
    });
    match &fire_scope {
        Some(identity) => {
            let key = identity.fire_key();
            let receipt = first_row(
                &txn.execute(&format!(
                    "{{ TriggerFire(filter: {{fire_key: {{_eq: \"{}\"}}}}, limit: 1) {{ request_id session_id created_at }} }}",
                    escape_graphql_string(&key),
                ))
                .await?,
                "TriggerFire",
            )?;
            fire_key = Some(key);
            match receipt {
                Some(receipt) => {
                    request_id = text(&receipt, "request_id");
                    session_id = text(&receipt, "session_id");
                    trace.passed(
                        "fire",
                        format!(
                            "fire admitted at {} into session {}",
                            receipt["created_at"].as_str().unwrap_or("unknown time"),
                            session_id.as_deref().unwrap_or("unknown")
                        ),
                    );
                    trace.passed("materialization", "the fire committed its request");
                }
                None => {
                    let last_error = observation
                        .last_error
                        .as_deref()
                        .map(str::trim)
                        .filter(|error| !error.is_empty());
                    let reason = attempted_this_doc.then_some(last_error).flatten();
                    let advice = if trigger.session_id_template.is_some()
                        && trigger.create_session != Some(true)
                    {
                        "If the rendered session does not exist yet, set create_session: true so the first fire creates it. "
                    } else {
                        ""
                    };
                    let no_rewind = if filter_passed && cursor_at_or_past_latest {
                        "Editing an EventSource, Trigger, or an already-arrived source document does not rewind the arrival cursor or create a new arrival, so past arrivals will not re-fire automatically; create a new source document to emit a fresh arrival. "
                    } else {
                        ""
                    };
                    let (detail, how, materialization) = match (reason, last_error) {
                        (Some(reason), _) => (
                            format!("no receipt for this document; the last attempt failed: {reason}"),
                            format!("{advice}{no_rewind}Fix the reported cause; the arrival is retried when configuration or the document changes."),
                            reason.to_owned(),
                        ),
                        (None, Some(prior_error)) => {
                            let scope = observation
                                .last_doc
                                .as_deref()
                                .map(|doc| format!(" (on {doc})"))
                                .unwrap_or_default();
                            (
                                format!("no receipt for this document; trigger last_error{scope}: {prior_error}"),
                                format!("{advice}{no_rewind}Inspect trigger last_error{scope}; a cursor past this arrival with no receipt means it was excluded or predates the Trigger."),
                                format!("no attempt recorded for this document; trigger last_error{scope}: {prior_error}"),
                            )
                        }
                        (None, None) => (
                            "no receipt for this document".to_owned(),
                            format!("{advice}{no_rewind}A cursor past this arrival with no receipt means it was excluded or predates the Trigger; otherwise wait for delivery."),
                            "no attempt recorded for this document".to_owned(),
                        ),
                    };
                    trace.failed("fire", detail, how);
                    trace.failed("materialization", materialization, "");
                }
            }
        }
        None if grouped || collection.is_none() => {
            if collection.is_some() {
                trace.not_checked(
                    "materialization",
                    "per-group triggers record their receipt per group",
                );
            } else {
                let detail = match (&observation.last_status, &observation.last_error) {
                    (Some(status), Some(error)) => format!("last status {status}: {error}"),
                    (Some(status), None) => format!("last status {status}"),
                    _ => "no fire attempted yet".to_owned(),
                };
                trace.not_checked("materialization", detail);
            }
        }
        None => {
            trace.not_checked("fire", "no source document to trace");
            trace.not_checked("materialization", "no source document to trace");
        }
    }

    let mut delivered = format!(
        "Trigger {trigger_id} is healthy; last status {}. Pass a source document to trace one delivery.",
        observation.last_status.as_deref().unwrap_or("none")
    );
    match &request_id {
        Some(id) => {
            let request = first_row(
                &txn.execute(&format!(
                    "{{ AgentRequest(filter: {{node_did: {{_eq: \"{}\"}}, request_id: {{_eq: \"{}\"}}}}, limit: 1) {{ session_id lifecycle_state failure_reason }} }}",
                    escape_graphql_string(owner),
                    escape_graphql_string(id),
                ))
                .await?,
                "AgentRequest",
            )?;
            match request {
                None => trace.failed(
                    "request",
                    format!("request {id} is missing"),
                    "Its receipt and request commit together, so a missing row is unreadable to this caller.",
                ),
                Some(request) => {
                    let state = request["lifecycle_state"].as_str().unwrap_or("unknown");
                    delivered = format!(
                        "Delivered: request {id} is {state} in session {}.",
                        session_id.as_deref().unwrap_or("unknown")
                    );
                    if RequestLifecycleState::is_terminal_str(Some(state))
                        && state != RequestLifecycleState::Completed.as_str()
                    {
                        trace.failed(
                            "request",
                            format!(
                                "request {id} ended {state}: {}",
                                request["failure_reason"].as_str().unwrap_or("no failure reason recorded")
                            ),
                            "The fire reached the agent; inspect the session for what stopped the request.",
                        );
                    } else {
                        trace.passed("request", format!("request {id} is {state}"));
                    }
                }
            }
        }
        None => trace.not_checked("request", "no admitted fire to follow"),
    }

    let metadata = json!({
        "trigger_id": trigger_id,
        "task_id": trigger.task_id,
        "source_collection": collection,
        "source_doc_id": doc_id,
        "fire_key": fire_key,
        "request_id": request_id,
        "session_id": session_id,
        "session_id_template": trigger.session_id_template,
        "create_session": trigger.create_session.unwrap_or(false),
        "max_fires_per_hour": trigger.effective_max_fires_per_hour(),
        "cursor": cursor.as_ref().map(|facts| json!({
            "after": facts.after.to_string(),
            "journal_head": facts.head.to_string(),
            "arrival": facts.latest_arrival.map(|a| a.to_string()),
            "earliest_arrival": facts.earliest_arrival.map(|a| a.to_string()),
            "latest_arrival": facts.latest_arrival.map(|a| a.to_string()),
        })),
        "last_status": observation.last_status,
        "last_error": observation.last_error,
        "last_fired_source_doc_id": observation.last_doc,
        "fire_count": observation.fire_count,
    });
    Ok(trace.finish(
        delivered,
        "Nothing is blocking delivery; use the request and session IDs to inspect the run.",
        metadata,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{AdmitAllProfiles, SignedHome};
    use crate::{apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::node_extension::Extensions;

    fn step<'a>(explanation: &'a TriggerExplanation, name: &str) -> &'a Value {
        explanation.metadata["steps"]
            .as_array()
            .expect("steps array")
            .iter()
            .find(|step| step["name"].as_str() == Some(name))
            .unwrap_or_else(|| panic!("missing step {name} in {}", explanation.metadata))
    }

    async fn apply(
        access: &gents_store::config_client::ConfigAccess,
        docs: Vec<(Collection, Value)>,
    ) -> Result<()> {
        let plan = DesiredStateApplyPlan::new(
            docs.into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
        )?;
        access
            .transact_write("test.trigger_explain.apply", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(txn, plan, &AdmitAllProfiles).await?;
                    Ok::<_, anyhow::Error>(())
                })
            })
            .await
    }

    #[nuclei::test]
    async fn explain_uses_latest_arrival_surfaces_last_error_and_notes_no_rewind() -> Result<()> {
        let home = SignedHome::start("trigger-explain-arrivals", Extensions::none()).await;
        let node_did = home.node_did().to_owned();
        let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
        home.node_access()
            .add_collection("type WorkItem { status: String }")
            .await?;
        apply(
            &home.user_access,
            vec![
                (
                    Collection::Task,
                    json!({
                        "node_did": node_did,
                        "task_id": "work-task",
                        "agent_did": agent.agent_did,
                        "prompt_template": "handle {{ doc.status }}",
                    }),
                ),
                (
                    Collection::EventSource,
                    json!({
                        "node_did": node_did,
                        "event_source_id": "work-src",
                        "source_collection": "WorkItem",
                        "event_kind": "created",
                        "filter": "{status: {_eq: \"ready\"}}",
                    }),
                ),
                (
                    Collection::Trigger,
                    json!({
                        "node_did": node_did,
                        "trigger_id": "work-trig",
                        "task_id": "work-task",
                        "source": {
                            "kind": "event",
                            "event_source_id": "work-src",
                        },
                    }),
                ),
            ],
        )
        .await?;

        // Earliest arrival (1): document created as "draft", does not match filter.
        let created = home
            .node_access()
            .write(
                "test.trigger_explain.create_doc",
                "mutation { create_WorkItem(input: { status: \"draft\" }) { _docID } }",
            )
            .await?;
        let doc_id = gents_store::graphql::created_doc_id(&created, "WorkItem")?;

        // Advance cursor to 1 (simulating skipping the initial filter miss).
        let agent_access = home.agent_access(&agent);
        agent_access
            .transact_write("test.trigger_explain.advance_cursor_1", |txn| {
                let owner = node_did.as_str();
                Box::pin(async move {
                    crate::event_consumer::advance(
                        txn,
                        owner,
                        &EventConsumer::Trigger {
                            trigger_id: "work-trig".into(),
                        },
                        "WorkItem",
                        "1",
                    )
                    .await
                })
            })
            .await?;

        // Latest arrival (2): document updated to "ready", now matches filter!
        home.node_access()
            .write(
                "test.trigger_explain.update_doc",
                &format!(
                    "mutation {{ update_WorkItem(docID: \"{}\", input: {{ status: \"ready\" }}) {{ _docID }} }}",
                    escape_graphql_string(&doc_id)
                ),
            )
            .await?;

        // Record a prior Trigger observation on a different doc to test Bug 2.
        let trigger_rows = home
            .node_access()
            .execute("{ Trigger(filter: {trigger_id: {_eq: \"work-trig\"}}) { _docID } }")
            .await?;
        let trigger_doc = trigger_rows["data"]["Trigger"][0]["_docID"]
            .as_str()
            .context("trigger doc id")?
            .to_owned();
        home.node_access()
            .write(
                "test.trigger_explain.set_last_error",
                &format!(
                    "mutation {{ update_Trigger(docID: \"{}\", input: {{ last_status: \"failed\", last_error: \"target session missing\", last_fired_source_doc_id: \"bae-other-doc\" }}) {{ _docID }} }}",
                    escape_graphql_string(&trigger_doc)
                ),
            )
            .await?;

        // 1. doc1 was created at arrival 1 ("draft"), cursor advanced to 1, then doc1 was edited
        //    to "ready". Filter now matches, cursor is at/past arrival 1, and there is no receipt:
        //    explain must report the no-rewind note and surface prior last_error from another doc.
        let edited_explanation = home
            .user_access
            .transact_readonly("test.trigger_explain.edited_past_cursor", |txn| {
                let owner = node_did.as_str();
                let doc_id = doc_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "work-trig", Some(doc_id)).await
                })
            })
            .await?;
        assert_eq!(
            step(&edited_explanation, "filter")["status"],
            json!("passed")
        );
        assert_eq!(
            step(&edited_explanation, "cursor")["status"],
            json!("passed")
        );
        assert_eq!(step(&edited_explanation, "fire")["status"], json!("failed"));
        assert_eq!(
            edited_explanation.metadata["cursor"]["earliest_arrival"],
            json!("1")
        );
        assert_eq!(
            edited_explanation.metadata["cursor"]["latest_arrival"],
            json!("1")
        );
        assert_eq!(edited_explanation.metadata["cursor"]["arrival"], json!("1"));
        assert_eq!(edited_explanation.metadata["last_status"], json!("failed"));
        assert_eq!(
            edited_explanation.metadata["last_error"],
            json!("target session missing")
        );
        assert_eq!(
            edited_explanation.metadata["last_fired_source_doc_id"],
            json!("bae-other-doc")
        );
        assert!(
            edited_explanation
                .how_to_proceed
                .contains("does not rewind the arrival cursor"),
            "expected no-rewind note in how_to_proceed, got: {}",
            edited_explanation.how_to_proceed
        );
        let fire_detail = step(&edited_explanation, "fire")["detail"]
            .as_str()
            .unwrap_or_default();
        assert!(
            fire_detail.contains("target session missing") && fire_detail.contains("bae-other-doc"),
            "expected prior last_error surfaced in fire step, got: {fire_detail}"
        );
        assert!(
            edited_explanation.answer.contains("target session missing"),
            "expected prior last_error in answer, got: {}",
            edited_explanation.answer
        );

        // 2. A fresh document arrives at cursor 2, ahead of trigger cursor 1:
        //    paging _documentArrivals finds arrival 2 (not only cursor 1) and reports cursor failure.
        let created_second = home
            .node_access()
            .write(
                "test.trigger_explain.create_second_doc",
                "mutation { create_WorkItem(input: { status: \"ready\" }) { _docID } }",
            )
            .await?;
        let doc2_id = gents_store::graphql::created_doc_id(&created_second, "WorkItem")?;
        let ahead_explanation = home
            .user_access
            .transact_readonly("test.trigger_explain.ahead_of_cursor", |txn| {
                let owner = node_did.as_str();
                let doc2_id = doc2_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "work-trig", Some(doc2_id)).await
                })
            })
            .await?;
        assert_eq!(
            step(&ahead_explanation, "filter")["status"],
            json!("passed")
        );
        assert_eq!(
            step(&ahead_explanation, "cursor")["status"],
            json!("failed"),
            "explanation metadata: {}",
            ahead_explanation.metadata
        );
        assert!(
            ahead_explanation.answer.starts_with("cursor:"),
            "expected cursor failure before fire, got: {}",
            ahead_explanation.answer
        );
        assert_eq!(
            ahead_explanation.metadata["cursor"]["earliest_arrival"],
            json!("2")
        );
        assert_eq!(
            ahead_explanation.metadata["cursor"]["latest_arrival"],
            json!("2")
        );
        assert_eq!(ahead_explanation.metadata["cursor"]["arrival"], json!("2"));
        assert_eq!(
            ahead_explanation.metadata["cursor"]["journal_head"],
            json!("2")
        );

        // 3. Advance cursor to 2 (at doc2's arrival, still no receipt): cursor passes and fire
        //    reports the no-rewind note.
        agent_access
            .transact_write("test.trigger_explain.advance_cursor_2", |txn| {
                let owner = node_did.as_str();
                Box::pin(async move {
                    crate::event_consumer::advance(
                        txn,
                        owner,
                        &EventConsumer::Trigger {
                            trigger_id: "work-trig".into(),
                        },
                        "WorkItem",
                        "2",
                    )
                    .await
                })
            })
            .await?;
        let past_explanation = home
            .user_access
            .transact_readonly("test.trigger_explain.at_latest", |txn| {
                let owner = node_did.as_str();
                let doc2_id = doc2_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "work-trig", Some(doc2_id)).await
                })
            })
            .await?;
        assert_eq!(step(&past_explanation, "filter")["status"], json!("passed"));
        assert_eq!(step(&past_explanation, "cursor")["status"], json!("passed"));
        assert_eq!(step(&past_explanation, "fire")["status"], json!("failed"));
        assert!(
            past_explanation
                .how_to_proceed
                .contains("does not rewind the arrival cursor"),
            "expected no-rewind note in how_to_proceed, got: {}",
            past_explanation.how_to_proceed
        );

        home.store.node.shutdown().await?;
        Ok(())
    }

    #[nuclei::test]
    async fn explain_records_broken_filter_as_structured_failure() -> Result<()> {
        let home = SignedHome::start("trigger-explain-broken-filter", Extensions::none()).await;
        let node_did = home.node_did().to_owned();
        let agent = home.create_agent("Worker", &AdmitAllProfiles).await;
        home.node_access()
            .add_collection("type Ticket { title: String }")
            .await?;
        apply(
            &home.user_access,
            vec![
                (
                    Collection::Task,
                    json!({
                        "node_did": node_did,
                        "task_id": "ticket-task",
                        "agent_did": agent.agent_did,
                        "prompt_template": "handle {{ doc.title }}",
                    }),
                ),
                (
                    Collection::EventSource,
                    json!({
                        "node_did": node_did,
                        "event_source_id": "bad-field-src",
                        "source_collection": "Ticket",
                        "event_kind": "created",
                        "filter": "{title: {_eq: \"open\"}}",
                    }),
                ),
                (
                    Collection::Trigger,
                    json!({
                        "node_did": node_did,
                        "trigger_id": "bad-field-trig",
                        "task_id": "ticket-task",
                        "source": {
                            "kind": "event",
                            "event_source_id": "bad-field-src",
                        },
                    }),
                ),
            ],
        )
        .await?;
        let src_rows = home
            .user_access
            .execute(
                "{ EventSource(filter: {event_source_id: {_eq: \"bad-field-src\"}}) { _docID } }",
            )
            .await?;
        let src_doc = src_rows["data"]["EventSource"][0]["_docID"]
            .as_str()
            .context("source doc id")?
            .to_owned();
        let update_filter = |filter: &'static str| {
            let user_access = home.user_access.clone();
            let src_doc = src_doc.clone();
            async move {
                let escaped = escape_graphql_string(&src_doc);
                let mutation = format!(
                    r#"mutation($input: EventSourceMutationInputArg!) {{ update_EventSource(filter: {{_docID: {{_eq: "{escaped}"}}}}, input: $input) {{ _docID }} }}"#
                );
                user_access
                    .transact_write("test.trigger_explain.update_filter", |txn| {
                        let mutation = &mutation;
                        Box::pin(async move {
                            txn.execute_client_signed_update(
                                mutation,
                                &json!({ "input": { "filter": filter } }),
                                gents_protocol::schemas::EVENT_SOURCE,
                            )
                            .await
                            .map(|_| ())
                        })
                    })
                    .await
            }
        };
        update_filter("{unknown_column: {_eq: \"open\"}}").await?;
        let created = home
            .node_access()
            .write(
                "test.trigger_explain.create_ticket",
                "mutation { create_Ticket(input: { title: \"hello\" }) { _docID } }",
            )
            .await?;
        let doc_id = gents_store::graphql::created_doc_id(&created, "Ticket")?;

        let explanation = home
            .user_access
            .transact_readonly("test.trigger_explain.broken_field_filter", |txn| {
                let owner = node_did.as_str();
                let doc_id = doc_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "bad-field-trig", Some(doc_id)).await
                })
            })
            .await?;
        assert_eq!(
            step(&explanation, "source_document")["status"],
            json!("passed")
        );
        assert_eq!(step(&explanation, "filter")["status"], json!("failed"));
        assert!(
            explanation.answer.starts_with("filter:"),
            "expected structured filter failure, got: {}",
            explanation.answer
        );
        assert!(
            explanation.how_to_proceed.contains("event-source update"),
            "expected repair advice in how_to_proceed, got: {}",
            explanation.how_to_proceed
        );

        // Also verify syntax-invalid filter stored on EventSource does not crash explain.
        update_filter("{broken syntax").await?;
        let syntax_explanation = home
            .user_access
            .transact_readonly("test.trigger_explain.broken_syntax_filter", |txn| {
                let owner = node_did.as_str();
                let doc_id = doc_id.as_str();
                Box::pin(async move {
                    explain_trigger_in_txn(txn, owner, "bad-field-trig", Some(doc_id)).await
                })
            })
            .await?;
        assert_eq!(
            step(&syntax_explanation, "filter")["status"],
            json!("failed")
        );
        assert!(
            syntax_explanation.answer.starts_with("filter:"),
            "expected structured syntax filter failure, got: {}",
            syntax_explanation.answer
        );

        home.store.node.shutdown().await?;
        Ok(())
    }
}
