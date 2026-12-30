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
        Err(error) if error.is_graphql_query_rejection() => {
            return Ok(FilterEvaluation::Failed(error.to_string()));
        }
        Err(error) => return Err(error.into()),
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
    arrival: Option<u64>,
}

enum CursorStatus {
    Absent,
    Unreadable { doc_id: String },
    Ready(CursorFacts),
}

async fn cursor_facts(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
    collection: &str,
    doc_id: Option<&str>,
) -> Result<CursorStatus> {
    let consumer = EventConsumer::Trigger {
        trigger_id: trigger_id.to_owned(),
    };
    let record =
        match event_source_cursor::inspect_for_source(txn, owner, &consumer, collection).await? {
            event_source_cursor::CursorLoad::Found(record) => record,
            event_source_cursor::CursorLoad::UndecodableContained { doc_id } => {
                return Ok(CursorStatus::Unreadable { doc_id });
            }
            event_source_cursor::CursorLoad::Absent => return Ok(CursorStatus::Absent),
        };
    let parse = |value: &Value, what: &str| -> Result<u64> {
        value
            .as_str()
            .with_context(|| format!("arrival journal omitted {what}"))?
            .parse()
            .with_context(|| format!("arrival journal {what} is not a position"))
    };
    let escaped_collection = escape_graphql_string(collection);
    let (head, arrival) = match doc_id {
        None => {
            let response = txn
                .execute(&format!(
                    "{{ _documentArrivals(collection: \"{escaped_collection}\", after: \"0\", limit: 1) {{ head }} }}",
                ))
                .await?;
            let page = &response["data"]["_documentArrivals"];
            (parse(&page["head"], "head")?, None)
        }
        Some(id) => {
            let response = txn
                .execute(&format!(
                    "{{ _documentArrivals(collection: \"{escaped_collection}\", after: \"0\", limit: 1, docID: [\"{}\"]) {{ head entries {{ cursor }} }} }}",
                    escape_graphql_string(id),
                ))
                .await?;
            let page = &response["data"]["_documentArrivals"];
            let head = parse(&page["head"], "head")?;
            let arrival = page["entries"]
                .as_array()
                .context("arrival journal omitted entries")?
                .first()
                .map(|entry| parse(&entry["cursor"], "cursor"))
                .transpose()?;
            (head, arrival)
        }
    };
    Ok(CursorStatus::Ready(CursorFacts {
        after: record
            .cursor
            .after
            .parse()
            .context("arrival cursor is not a position")?,
        head,
        arrival,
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
    let trigger_kind = match &trigger.source {
        TriggerSource::Event { .. } => crate::task_delivery::TriggerKind::Event,
        TriggerSource::Schedule { .. } => crate::task_delivery::TriggerKind::Schedule,
    };
    let mut is_command_task = false;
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
        Some(task) if task.command.is_some() => {
            is_command_task = true;
            match crate::task_delivery::validate_command_delivery(
                trigger_kind,
                trigger.session_id_template.is_some(),
            ) {
                Ok(()) => trace.passed(
                    "task",
                    format!(
                        "Task {} is enabled and runs a command on this node",
                        trigger.task_id
                    ),
                ),
                Err(error) => {
                    let how = if trigger_kind == crate::task_delivery::TriggerKind::Event {
                        "Command Tasks run only from a schedule or manual fire; switch the Trigger to a schedule source or target an agent Task."
                    } else if trigger.create_session == Some(true) {
                        "Command Tasks have no session; clear session_id_template and set create_session: false on this Trigger."
                    } else {
                        "Command Tasks have no session; clear session_id_template on this Trigger."
                    };
                    trace.failed(
                        "task",
                        format!(
                            "Task {} is a command Task with invalid trigger delivery: {error}",
                            trigger.task_id
                        ),
                        how,
                    );
                }
            }
        }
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
        None => CursorStatus::Absent,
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
    let attempted_this_doc =
        doc_id.as_ref().is_some() && observation.last_doc.as_ref() == doc_id.as_ref();
    let recorded_fire_for_doc = !is_command_task
        && attempted_this_doc
        && observation.fire_count > 0
        && matches!(
            observation.last_status.as_deref(),
            Some("fired" | "duplicate")
        );
    if grouped {
        for step in ["cursor", "fire"] {
            trace.not_checked(
                step,
                "per-group triggers fire per correlation group, not per arrival",
            );
        }
    } else if source.is_some() {
        match &cursor {
            CursorStatus::Absent => trace.failed(
                "cursor",
                "no arrival cursor for this Trigger",
                "A running runtime seeds the cursor when the Trigger registers; start the runtime or recreate the Trigger.",
            ),
            CursorStatus::Unreadable { doc_id } => trace.failed(
                "cursor",
                format!("arrival cursor {doc_id} exists but its checkpoint cannot be decoded"),
                format!(
                    "Inspect or repair EventSourceCursor {doc_id}; its `after` checkpoint is missing or invalid, so recreating the Trigger will not replace the occupied cursor_key."
                ),
            ),
            CursorStatus::Ready(facts) => match (facts.arrival, doc_id.as_deref()) {
                (Some(arrival), Some(_)) if arrival > facts.after && recorded_fire_for_doc => {
                    trace.not_checked(
                        "cursor",
                        format!(
                            "document arrived at {arrival}, ahead of checkpoint {} (journal head {}), but trigger already recorded last_status {:?} for this document; checkpoint advancement is pending",
                            facts.after,
                            facts.head,
                            observation.last_status.as_deref().unwrap_or("fired")
                        ),
                    );
                }
                (Some(arrival), Some(_)) if arrival > facts.after => trace.failed(
                    "cursor",
                    format!(
                        "document arrived at {arrival}, ahead of cursor {} (journal head {})",
                        facts.after, facts.head
                    ),
                    "Delivery has not reached it. Confirm the runtime is running; an earlier arrival may be parked, see last_error.",
                ),
                (Some(arrival), _) => trace.passed(
                    "cursor",
                    format!(
                        "cursor {} is at or past arrival {arrival} (journal head {})",
                        facts.after, facts.head
                    ),
                ),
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
    let mut receipt_unavailable = false;
    let cursor_at_or_past_arrival = matches!(
        &cursor,
        CursorStatus::Ready(facts) if facts.arrival.is_some_and(|arrival| facts.after >= arrival)
    );
    let past_without_rewind = filter_passed && cursor_at_or_past_arrival;
    match &fire_scope {
        Some(identity) => {
            let key = identity.fire_key();
            let receipts = txn.execute(&format!(
                    "{{ TriggerFire(filter: {{fire_key: {{_eq: \"{}\"}}}}) {{ request_id created_at owner_did session_id filed_under {{ node_did session_id }} }} }}",
                    escape_graphql_string(&key),
                ))
                .await?;
            let receipt = receipts["data"]["TriggerFire"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|receipt| {
                    receipt["owner_did"] == receipt["filed_under"]["node_did"]
                        && receipt["session_id"] == receipt["filed_under"]["session_id"]
                })
                .cloned();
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
                None if is_command_task => {
                    trace.failed(
                        "fire",
                        "command tasks cannot fire from an event Trigger",
                        "Switch the Trigger to a schedule source or target an agent Task.",
                    );
                    trace.not_checked(
                        "materialization",
                        "command tasks run directly on the node without creating an AgentRequest or AgentSession",
                    );
                }
                None if recorded_fire_for_doc => {
                    receipt_unavailable = true;
                    let status = observation.last_status.as_deref().unwrap_or("fired");
                    trace.not_checked(
                        "fire",
                        format!(
                            "trigger recorded last_status {status:?} (fire_count {}) for this document, but no readable TriggerFire receipt was found for this caller (likely unreadable under ACP, deleted, or filed differently)",
                            observation.fire_count
                        ),
                    );
                    trace.not_checked(
                        "materialization",
                        "cannot verify request materialization without a readable TriggerFire receipt",
                    );
                }
                None => {
                    let status_is_success = matches!(
                        observation.last_status.as_deref(),
                        Some("fired" | "duplicate" | "skipped")
                    );
                    let active_last_error = (!status_is_success)
                        .then_some(observation.last_error.as_deref())
                        .flatten()
                        .map(str::trim)
                        .filter(|error| !error.is_empty());
                    let reason = attempted_this_doc.then_some(active_last_error).flatten();
                    let advice = if trigger.session_id_template.is_some()
                        && trigger.create_session != Some(true)
                    {
                        "If the rendered session does not exist yet, set create_session: true so the first fire creates it. "
                    } else {
                        ""
                    };
                    let no_rewind = "Editing an EventSource, Trigger, or an already-arrived source document does not rewind the arrival cursor or create a new arrival, so past arrivals will not re-fire automatically; create a new source document to emit a fresh arrival.";
                    let (detail, how, materialization) = match (reason, active_last_error) {
                        (Some(reason), _) => (
                            format!(
                                "no receipt for this document; the last attempt failed: {reason}"
                            ),
                            if past_without_rewind {
                                format!("{advice}Fix the reported cause. {no_rewind}")
                            } else {
                                format!(
                                    "{advice}Fix the reported cause; the arrival is retried when configuration or the document changes."
                                )
                            },
                            reason.to_owned(),
                        ),
                        (None, Some(prior_error)) => {
                            let scope = match observation.last_doc.as_deref() {
                                Some(doc) => format!("on {doc}"),
                                None => "on an unrecorded document".to_owned(),
                            };
                            (
                                format!(
                                    "no receipt for this document (separate trigger last_error {scope}: {prior_error})"
                                ),
                                if past_without_rewind {
                                    format!("{advice}{no_rewind} Also inspect trigger last_error {scope}.")
                                } else {
                                    format!(
                                        "{advice}Inspect trigger last_error {scope}; otherwise wait for delivery."
                                    )
                                },
                                format!(
                                    "no attempt recorded for this document (separate trigger last_error {scope}: {prior_error})"
                                ),
                            )
                        }
                        (None, None) => (
                            "no receipt for this document".to_owned(),
                            if past_without_rewind {
                                format!("{advice}{no_rewind}")
                            } else {
                                format!(
                                    "{advice}A cursor past this arrival with no receipt means it was excluded or predates the Trigger; otherwise wait for delivery."
                                )
                            },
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
                let last_status = observation
                    .last_status
                    .as_deref()
                    .map(str::trim)
                    .filter(|status| !status.is_empty());
                let status_is_success =
                    matches!(last_status, Some("fired" | "duplicate" | "skipped"));
                let active_error = (!status_is_success)
                    .then_some(observation.last_error.as_deref())
                    .flatten()
                    .map(str::trim)
                    .filter(|error| !error.is_empty());
                let status_failed = last_status
                    .is_some_and(|status| !matches!(status, "fired" | "duplicate" | "skipped"));
                if is_command_task && (status_failed || active_error.is_some()) {
                    let status = last_status.unwrap_or("error");
                    let detail = match active_error {
                        Some(error) => {
                            format!("command task fire failed (last_status {status}): {error}")
                        }
                        None => format!("command task fire recorded last_status {status}"),
                    };
                    trace.failed(
                        "materialization",
                        detail,
                        "Resolve the reported error on the command Task or host permissions before inspecting execution output.",
                    );
                } else {
                    let detail = match (last_status, active_error) {
                        (Some(status), Some(error)) => format!("last status {status}: {error}"),
                        (Some(status), None) => format!("last status {status}"),
                        _ => "no fire attempted yet".to_owned(),
                    };
                    trace.not_checked("materialization", detail);
                }
            }
        }
        None => {
            trace.not_checked("fire", "no source document to trace");
            trace.not_checked("materialization", "no source document to trace");
        }
    }

    let mut delivered = if is_command_task && fire_scope.is_none() {
        let status = observation
            .last_status
            .as_deref()
            .map(str::trim)
            .filter(|status| !status.is_empty())
            .unwrap_or("none");
        format!(
            "Trigger {trigger_id} is healthy (command task); last status {status} (fire_count {}).",
            observation.fire_count
        )
    } else {
        format!(
            "Trigger {trigger_id} is healthy; last status {}. Pass a source document to trace one delivery.",
            observation.last_status.as_deref().unwrap_or("none")
        )
    };
    match &request_id {
        Some(id) => {
            let filed = gents_protocol::session::filed_under_filter(
                owner,
                session_id.as_deref().unwrap_or_default(),
            );
            let request = first_row(
                &txn.execute(&format!(
                    "{{ AgentRequest(filter: {{{filed}, node_did: {{_eq: \"{}\"}}, request_id: {{_eq: \"{}\"}}}}, limit: 1) {{ session_id lifecycle_state failure_reason }} }}",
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
        None if receipt_unavailable => {
            let status = observation.last_status.as_deref().unwrap_or("fired");
            delivered = format!(
                "Trigger {trigger_id} recorded a fire (last_status {status}, fire_count {}) for document {}, but no readable TriggerFire receipt was found for this caller.",
                observation.fire_count,
                doc_id.as_deref().unwrap_or("unknown")
            );
            trace.not_checked(
                "request",
                "cannot follow request because no readable TriggerFire receipt was found for this caller",
            );
        }
        None if is_command_task => {
            trace.not_checked(
                "request",
                "command tasks run directly on the node and do not create an AgentRequest",
            );
        }
        None => trace.not_checked("request", "no admitted fire to follow"),
    }

    let next_step = if receipt_unavailable {
        "The trigger recorded a fire, so do not treat the missing receipt as a missed fire. A likely cause is ACP visibility on the target agent/session; verify the trigger's downstream output directly, or ask the tenant owner or operator for Agent#reader or AgentSession#reader to inspect the receipt and session."
    } else if is_command_task {
        "Command tasks run directly on the node without creating an AgentRequest or AgentSession; inspect the Trigger's last_run or execution logs to check command execution."
    } else {
        "Nothing is blocking delivery; use the request and session IDs to inspect the run."
    };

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
        "cursor": match &cursor {
            CursorStatus::Absent => Value::Null,
            CursorStatus::Unreadable { doc_id } => json!({
                "doc_id": doc_id,
                "unreadable": true,
            }),
            CursorStatus::Ready(facts) => json!({
                "after": facts.after.to_string(),
                "journal_head": facts.head.to_string(),
                "arrival": facts.arrival.map(|a| a.to_string()),
            }),
        },
        "last_status": observation.last_status,
        "last_error": observation.last_error,
        "last_fired_source_doc_id": observation.last_doc,
        "fire_count": observation.fire_count,
    });
    Ok(trace.finish(delivered, next_step, metadata))
}

#[cfg(test)]
mod tests;
