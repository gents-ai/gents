use std::collections::BTreeSet;

use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use gents_documents::{parse_once_at, ScheduleCadence, TriggerSource};
use gents_protocol::document_query::{fields, rows, Filter, Query, Selection};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;
use serde_json::{json, Value};

use super::capture::runs::{fired_since, prior_runs};
use super::install::{
    bind_fixture_actors, create_document_with_signing, resolve_seed_signing_schema,
    seed_schema_incompatible_outcome, SeedSigningSchema,
};
use super::outcome::{failed_fires_of_trigger, FailedFires, FireFailure};
use super::scope::{resolve_trial_triggers, TrialScope};
use super::stage::StageEnv;
use super::submit::{
    await_event_sources, await_fire, FireWait, SeedRead, StageSubmission, Watched,
};
use crate::runner::cluster::NodeHandle;
use crate::runner::executor::{StageSpec, TrialSpec};
use crate::runner::harness::{CallbackDelivery, ScheduleSelector, StageAction};
use crate::OutcomeKind;

/// Runs a harness seed: the document it writes, if any, and how its wait ended.
pub(super) async fn run(
    spec: &TrialSpec,
    env: &StageEnv<'_>,
    node: &NodeHandle,
    access: &ConfigAccess,
    stage: &StageSpec,
    action: &StageAction,
    seen_prompt_stage: bool,
) -> Result<(Option<String>, StageSubmission)> {
    await_event_sources(node).await?;
    let since = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
    let wait = FireWait {
        node,
        access,
        scope: env.scope,
        stage,
        since: &since,
    };
    match action {
        StageAction::FireSchedule(selector) => {
            let current = env.scope.snapshot();
            let due = match DueSchedule::resolve(access, &current, selector).await? {
                Ok(due) => due,
                Err(detail) => return Ok((None, unconfigured(detail))),
            };
            env.scope.record_trigger(&due.trigger_id);
            let submission = await_fire(&wait, &mut Watched::Schedule(due)).await?;
            Ok((None, submission))
        }
        StageAction::DeliverCallback(delivery) => {
            let sent = match Delivery::send(spec, node, access, delivery, seen_prompt_stage).await?
            {
                DeliveryOutcome::Sent(sent) => sent,
                DeliveryOutcome::Unconfigured(detail) => return Ok((None, unconfigured(detail))),
                DeliveryOutcome::IncompatibleSchema(detail) => {
                    return Ok((
                        None,
                        StageSubmission::Failed {
                            kind: seed_schema_incompatible_outcome(seen_prompt_stage),
                            detail: Some(detail),
                        },
                    ));
                }
            };
            let doc_id = sent.doc_id.clone();
            env.scope.record_seed_doc(&doc_id);
            let submission = await_fire(&wait, &mut Watched::Delivery(sent)).await?;
            Ok((Some(doc_id), submission))
        }
    }
}

/// The subject left nothing for the stage to run.
fn unconfigured(detail: String) -> StageSubmission {
    StageSubmission::Failed {
        kind: OutcomeKind::ModelAcceptance,
        detail: Some(detail),
    }
}

/// One enabled schedule Trigger whose cursor the stage keeps due until the
/// runtime's own schedule tick fires it.
pub(super) struct DueSchedule {
    pub(super) trigger_id: String,
    schedule_id: String,
    prior: BTreeSet<String>,
}

impl DueSchedule {
    /// The one enabled schedule Trigger `selector` names, or why there is
    /// not exactly one.
    pub(super) async fn resolve(
        access: &ConfigAccess,
        scope: &TrialScope,
        selector: &ScheduleSelector,
    ) -> Result<Result<Self, String>> {
        use fields::trigger;
        let query = Query::select(
            Selection::doc_id()
                .field(trigger::TRIGGER_ID)
                .field(trigger::TASK_ID)
                .field(trigger::SOURCE)
                .field(trigger::ENABLED),
        )
        .filter(Filter::eq(trigger::NODE_DID, &scope.node_did))
        .render();
        let response = access.read(&query).await?;
        let owned = resolve_trial_triggers(access, scope).await?;
        let matching: Vec<(&str, String)> = rows(&response, "Trigger")
            .iter()
            .filter_map(|row| {
                let schedule_id = selected_schedule_id(row, selector)?;
                let trigger_id = row["trigger_id"].as_str()?;
                owned
                    .contains(trigger_id)
                    .then_some((trigger_id, schedule_id))
            })
            .collect();
        let [(trigger_id, schedule_id)] = matching.as_slice() else {
            let names: Vec<&str> = matching.iter().map(|(id, _)| *id).collect();
            return Ok(Err(format!(
                "{selector:?} names {} enabled schedule triggers ({}); a schedule fire needs exactly one",
                names.len(),
                names.join(", ")
            )));
        };
        Ok(Ok(Self {
            trigger_id: (*trigger_id).to_owned(),
            schedule_id: schedule_id.clone(),
            prior: prior_runs(access).await?,
        }))
    }

    /// The fire is looked for after the cursor is read: a fire writes its
    /// request before it advances the cursor, so a cursor seen advanced with
    /// no request seen was not advanced by this stage's fire.
    ///
    /// Runs strictly over the trial User's authenticated `ConfigAccess::Graphql`
    /// (`update_Trigger`, `update_Schedule`), which obeys `Tenant.lean`
    /// `tenant_configuration#update` so a tenant User can only make its own
    /// schedules and Triggers due.
    pub(super) async fn observe(&self, wait: &FireWait<'_>) -> Result<SeedRead> {
        let node_did = wait.node.did();
        let filter = Filter::eq(fields::trigger::NODE_DID, node_did).and(Filter::eq(
            fields::trigger::TRIGGER_ID,
            self.trigger_id.as_str(),
        ));
        let cursor_query = Query::select(
            Selection::doc_id()
                .field(fields::trigger::NEXT_RUN_AT)
                .field(fields::trigger::ENABLED)
                .field(fields::trigger::TENANT_ID),
        )
        .filter(filter)
        .limit(2)
        .render();
        let response = wait
            .access
            .read(&cursor_query)
            .await
            .context("reading the schedule trigger cursor")?;
        let cursor_rows = rows(&response, gents_protocol::schemas::TRIGGER_NAME);
        anyhow::ensure!(cursor_rows.len() <= 1, "ambiguous scoped schedule trigger");
        let trigger_row = cursor_rows.first();
        let cursor = trigger_row
            .and_then(|row| row.get("next_run_at"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let enabled = trigger_row
            .and_then(|row| row.get("enabled"))
            .and_then(Value::as_bool);
        let tenant_id = trigger_row
            .and_then(|row| row.get("tenant_id"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let current = wait.scope.snapshot();
        let fires =
            failed_fires_of_trigger(wait.access, &current, wait.since, &self.trigger_id).await?;
        let fired = fired_since(wait.access, &self.trigger_id, &self.prior).await?;
        let now = Utc::now();
        if fired.is_none() && fires.failures.is_empty() && enabled != Some(false) {
            let due_at = now.to_rfc3339_opts(SecondsFormat::Secs, true);
            let handled_once = make_once_schedule_due(
                wait.access,
                node_did,
                tenant_id.as_deref(),
                &self.trigger_id,
                &self.schedule_id,
                now,
                &due_at,
            )
            .await?;
            if !handled_once && !due(cursor.as_deref(), now) {
                make_trigger_cursor_due(wait.access, node_did, &self.trigger_id, now, &due_at)
                    .await?;
            }
        }
        Ok(SeedRead {
            fires,
            quiet: false,
            fired: fired.map(|request_id| (request_id, Some(self.trigger_id.clone()))),
        })
    }
}

fn schedule_tenant_filter(
    node_did: &str,
    tenant_id: Option<&str>,
    schedule_id: &str,
) -> Filter<fields::schedule::Doc> {
    let base = Filter::eq(fields::schedule::NODE_DID, node_did)
        .and(Filter::eq(fields::schedule::SCHEDULE_ID, schedule_id));
    match tenant_id.filter(|id| !id.is_empty()) {
        Some(tenant) => base.and(Filter::eq(fields::schedule::TENANT_ID, tenant)),
        None => base.and(Filter::any([
            Filter::eq(fields::schedule::TENANT_ID, ""),
            Filter::is_null(fields::schedule::TENANT_ID),
        ])),
    }
}

fn trigger_tenant_filter(node_did: &str, tenant_id: Option<&str>) -> Filter<fields::trigger::Doc> {
    let base = Filter::eq(fields::trigger::NODE_DID, node_did);
    match tenant_id.filter(|id| !id.is_empty()) {
        Some(tenant) => base.and(Filter::eq(fields::trigger::TENANT_ID, tenant)),
        None => base.and(Filter::any([
            Filter::eq(fields::trigger::TENANT_ID, ""),
            Filter::is_null(fields::trigger::TENANT_ID),
        ])),
    }
}

async fn make_once_schedule_due(
    access: &ConfigAccess,
    node_did: &str,
    tenant_id: Option<&str>,
    trigger_id: &str,
    schedule_id: &str,
    now: DateTime<Utc>,
    due_at: &str,
) -> Result<bool> {
    let schedule_query = Query::select(Selection::doc_id().field(fields::schedule::CADENCE))
        .filter(schedule_tenant_filter(node_did, tenant_id, schedule_id))
        .limit(2)
        .render();
    let response = access
        .read(&schedule_query)
        .await
        .context("reading the schedule cadence")?;
    let schedule_rows = rows(&response, gents_protocol::schemas::SCHEDULE_NAME);
    anyhow::ensure!(schedule_rows.len() <= 1, "ambiguous scoped schedule");
    let Some(schedule_row) = schedule_rows.first() else {
        return Ok(false);
    };
    let Ok(ScheduleCadence::Once { at }) =
        serde_json::from_value::<ScheduleCadence>(schedule_row["cadence"].clone())
    else {
        return Ok(false);
    };
    if !parse_once_at(&at).is_ok_and(|scheduled| scheduled > now) {
        return Ok(true);
    }
    let triggers_query = Query::select(
        Selection::doc_id()
            .field(fields::trigger::TRIGGER_ID)
            .field(fields::trigger::ENABLED)
            .field(fields::trigger::SOURCE),
    )
    .filter(trigger_tenant_filter(node_did, tenant_id))
    .render();
    let variables = json!({
        "input": {
            "cadence": { "kind": "once", "at": due_at }
        }
    });
    access
        .transact_signed_conflict_rebuild("eval.schedule.make_once_due", |txn| {
            let triggers_query = &triggers_query;
            let schedule_query = &schedule_query;
            let variables = &variables;
            Box::pin(async move {
                let trigger_response = txn.run(triggers_query).await?;
                let trigger_rows = rows(&trigger_response, gents_protocol::schemas::TRIGGER_NAME);
                let mut selected_active = false;
                let mut sibling_trigger_id = None;
                for row in trigger_rows {
                    let Ok(TriggerSource::Schedule {
                        schedule_id: row_schedule_id,
                    }) = serde_json::from_value::<TriggerSource>(row["source"].clone())
                    else {
                        continue;
                    };
                    if row_schedule_id != schedule_id || row["enabled"].as_bool() == Some(false) {
                        continue;
                    }
                    let row_trigger_id = row["trigger_id"].as_str().unwrap_or_default();
                    if row_trigger_id == trigger_id {
                        selected_active = true;
                    } else if sibling_trigger_id.is_none() {
                        sibling_trigger_id = Some(row_trigger_id.to_owned());
                    }
                }
                if !selected_active {
                    return Ok(true);
                }
                if let Some(sibling) = sibling_trigger_id {
                    anyhow::bail!(
                        "refusing to advance shared one-shot schedule {schedule_id}: enabled trigger {sibling} also references it"
                    );
                }
                let schedule_response = txn.run(schedule_query).await?;
                let schedule_rows =
                    rows(&schedule_response, gents_protocol::schemas::SCHEDULE_NAME);
                anyhow::ensure!(schedule_rows.len() <= 1, "ambiguous scoped schedule");
                let Some(schedule_row) = schedule_rows.first() else {
                    return Ok(false);
                };
                let Some(schedule_doc_id) = schedule_row.get("_docID").and_then(Value::as_str)
                else {
                    return Ok(false);
                };
                let Ok(ScheduleCadence::Once { at }) =
                    serde_json::from_value::<ScheduleCadence>(schedule_row["cadence"].clone())
                else {
                    return Ok(false);
                };
                if !parse_once_at(&at).is_ok_and(|scheduled| scheduled > now) {
                    return Ok(true);
                }
                let mutation = format!(
                    r#"mutation($input: ScheduleMutationInputArg!) {{ update_Schedule(docID: "{}", input: $input) {{ _docID }} }}"#,
                    escape_graphql_string(schedule_doc_id)
                );
                txn.execute_client_signed_update(
                    &mutation,
                    variables,
                    gents_protocol::schemas::SCHEDULE,
                )
                .await?;
                Ok(true)
            })
        })
        .await
        .context("making the one-shot schedule due")
}

async fn make_trigger_cursor_due(
    access: &ConfigAccess,
    node_did: &str,
    trigger_id: &str,
    now: DateTime<Utc>,
    due_at: &str,
) -> Result<()> {
    let cursor_query = Query::select(
        Selection::doc_id()
            .field(fields::trigger::ENABLED)
            .field(fields::trigger::NEXT_RUN_AT),
    )
    .filter(
        Filter::eq(fields::trigger::NODE_DID, node_did)
            .and(Filter::eq(fields::trigger::TRIGGER_ID, trigger_id)),
    )
    .limit(2)
    .render();
    let variables = json!({
        "input": {
            "next_run_at": due_at
        }
    });
    access
        .transact_signed_conflict_rebuild("eval.schedule.make_due", |txn| {
            let cursor_query = &cursor_query;
            let variables = &variables;
            Box::pin(async move {
                let response = txn.run(cursor_query).await?;
                let cursor_rows = rows(&response, gents_protocol::schemas::TRIGGER_NAME);
                anyhow::ensure!(cursor_rows.len() <= 1, "ambiguous scoped schedule trigger");
                let Some(row) = cursor_rows.first() else {
                    return Ok(());
                };
                if row.get("enabled").and_then(Value::as_bool) == Some(false) {
                    return Ok(());
                }
                let cursor = row.get("next_run_at").and_then(Value::as_str);
                if due(cursor, now) {
                    return Ok(());
                }
                let Some(doc_id) = row.get("_docID").and_then(Value::as_str) else {
                    return Ok(());
                };
                let mutation = format!(
                    r#"mutation($input: TriggerMutationInputArg!) {{ update_Trigger(docID: "{}", input: $input) {{ _docID }} }}"#,
                    escape_graphql_string(doc_id)
                );
                txn.execute_client_signed_update(
                    &mutation,
                    variables,
                    gents_protocol::schemas::TRIGGER,
                )
                .await?;
                Ok(())
            })
        })
        .await
        .context("making the schedule trigger due")
}

fn selected_schedule_id(row: &Value, selector: &ScheduleSelector) -> Option<String> {
    let Ok(TriggerSource::Schedule { schedule_id }) =
        serde_json::from_value::<TriggerSource>(row["source"].clone())
    else {
        return None;
    };
    let named = |wanted: &Option<String>, held: Option<&str>| {
        wanted.as_deref().is_none_or(|wanted| held == Some(wanted))
    };
    (row["enabled"].as_bool() != Some(false)
        && named(&selector.schedule_id, Some(&schedule_id))
        && named(&selector.trigger_id, row["trigger_id"].as_str())
        && named(&selector.task_id, row["task_id"].as_str()))
    .then_some(schedule_id)
}

#[cfg(test)]
fn selected(row: &Value, selector: &ScheduleSelector) -> bool {
    selected_schedule_id(row, selector).is_some()
}

fn due(next_run_at: Option<&str>, now: DateTime<Utc>) -> bool {
    next_run_at
        .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
        .is_some_and(|at| at <= now)
}

/// One document written to a callback binding's event source, and the
/// invocation its arrival owes that binding.
pub(super) struct Delivery {
    pub(super) binding_id: String,
    pub(super) doc_id: String,
    idempotency_key: String,
}

pub(super) enum DeliveryOutcome {
    Sent(Delivery),
    Unconfigured(String),
    IncompatibleSchema(String),
}

impl Delivery {
    /// Writes the document where `delivery`'s binding listens, or says why
    /// the binding cannot be delivered to. Operational/transport errors
    /// propagate via the outer `Result` (`Infrastructure` / `not_evidence`).
    pub(super) async fn send(
        spec: &TrialSpec,
        node: &NodeHandle,
        access: &ConfigAccess,
        delivery: &CallbackDelivery,
        seen_prompt_stage: bool,
    ) -> Result<DeliveryOutcome> {
        let node_did = node.did();
        let binding_id = &delivery.binding_id;
        let collection = match source_collection(access, node_did, binding_id).await? {
            Ok(collection) => collection,
            Err(detail) => return Ok(DeliveryOutcome::Unconfigured(detail)),
        };
        let bound_document = bind_fixture_actors(&delivery.document, node_did, &spec.evaluator_did);
        let schema = match resolve_seed_signing_schema(
            spec,
            access,
            &collection,
            &bound_document,
            seen_prompt_stage,
        )
        .await?
        {
            SeedSigningSchema::Target(schema) => schema,
            SeedSigningSchema::Incompatible(detail) => {
                return Ok(DeliveryOutcome::IncompatibleSchema(format!(
                    "callback binding {binding_id} targets collection {collection}: {detail}"
                )));
            }
            SeedSigningSchema::Unauthored(detail) => {
                return Ok(DeliveryOutcome::Unconfigured(format!(
                    "callback binding {binding_id} targets collection {collection}: {detail}"
                )));
            }
        };
        let doc_id = match create_document_with_signing(
            access,
            "eval.trial.deliver_callback",
            &collection,
            &bound_document,
            Some(&schema),
        )
        .await
        {
            Ok(doc_id) => doc_id,
            Err(error)
                if gents_store::config_client::is_permanent_write_rejection_error(
                    error.as_ref(),
                ) =>
            {
                return Ok(DeliveryOutcome::IncompatibleSchema(format!(
                    "delivering to callback binding {binding_id} collection {collection}: {error:#}"
                )));
            }
            Err(error) => {
                return Err(error.context(format!(
                    "delivering to callback binding {binding_id} collection {collection}"
                )));
            }
        };
        Ok(DeliveryOutcome::Sent(Self {
            idempotency_key: gents_protocol::trigger_delivery::idempotency_key(
                binding_id,
                &collection,
                &doc_id,
            ),
            binding_id: binding_id.clone(),
            doc_id,
        }))
    }

    pub(super) async fn observe(&self, wait: &FireWait<'_>) -> Result<SeedRead> {
        use fields::callback_invocation as invocation;
        let query = Query::select(
            Selection::doc_id()
                .field(invocation::INVOCATION_ID)
                .field(invocation::CALLBACK_ID)
                .field(invocation::LIFECYCLE_STATE)
                .field(invocation::ATTEMPTS)
                .field(invocation::ACTION_JOURNAL)
                .field(invocation::ERROR),
        )
        .filter(
            Filter::eq(invocation::OWNER_NODE_DID, wait.node.did()).and(Filter::eq(
                invocation::IDEMPOTENCY_KEY,
                self.idempotency_key.as_str(),
            )),
        )
        .render();
        let response = wait.access.read(&query).await?;
        for row in rows(&response, "CallbackInvocation") {
            let Some(state) = row["lifecycle_state"].as_str() else {
                continue;
            };
            let callback_id = row["callback_id"].as_str().unwrap_or_default();
            let action_journal = row["action_journal"].as_str();
            let attempts = row["attempts"].as_i64().unwrap_or(0);
            if !gents_automation::triggers::callback::invocation_is_final_with_access(
                wait.access,
                wait.node.did(),
                callback_id,
                state,
                action_journal,
                attempts,
            )
            .await?
            {
                continue;
            }
            if state == "succeeded" {
                return Ok(SeedRead {
                    fires: FailedFires::default(),
                    quiet: false,
                    fired: row["invocation_id"]
                        .as_str()
                        .map(|invocation_id| (invocation_id.to_owned(), None)),
                });
            }
            let invocation_id = row["invocation_id"].as_str().unwrap_or("unknown");
            let error = row["error"]
                .as_str()
                .filter(|text| !text.is_empty())
                .unwrap_or("no error recorded");
            return Ok(SeedRead {
                fires: FailedFires {
                    failures: vec![FireFailure::Error],
                    detail: Some(format!(
                        "callback binding {} invocation {invocation_id} {state}: {error}",
                        self.binding_id
                    )),
                },
                quiet: false,
                fired: None,
            });
        }
        Ok(SeedRead {
            fires: FailedFires::default(),
            quiet: false,
            fired: None,
        })
    }
}

/// The collection the enabled binding `binding_id` listens on for single
/// documents.
async fn source_collection(
    access: &ConfigAccess,
    node_did: &str,
    binding_id: &str,
) -> Result<Result<String, String>> {
    use fields::{callback_binding as binding, event_source as source};
    let query = Query::select(
        Selection::doc_id()
            .field(binding::EVENT_SOURCE_ID)
            .field(binding::ENABLED),
    )
    .filter(
        Filter::eq(binding::NODE_DID, node_did).and(Filter::eq(binding::BINDING_ID, binding_id)),
    )
    .render();
    let response = access.read(&query).await?;
    let [bound] = rows(&response, "CallbackBinding") else {
        return Ok(Err(format!(
            "no one callback binding is named {binding_id}"
        )));
    };
    if bound["enabled"].as_bool() == Some(false) {
        return Ok(Err(format!("callback binding {binding_id} is disabled")));
    }
    let event_source_id = bound["event_source_id"]
        .as_str()
        .context("a callback binding names no event source")?;
    let query = Query::select(
        Selection::doc_id()
            .field(source::SOURCE_COLLECTION)
            .field(source::GROUP),
    )
    .filter(
        Filter::eq(source::NODE_DID, node_did)
            .and(Filter::eq(source::EVENT_SOURCE_ID, event_source_id)),
    )
    .render();
    let response = access.read(&query).await?;
    let [listened] = rows(&response, "EventSource") else {
        return Ok(Err(format!(
            "callback binding {binding_id} listens on no one event source named {event_source_id}"
        )));
    };
    if !listened["group"].is_null() {
        return Ok(Err(format!(
            "event source {event_source_id} delivers groups; a callback delivery stage delivers one document"
        )));
    }
    Ok(Ok(listened["source_collection"]
        .as_str()
        .context("an event source names no collection")?
        .to_owned()))
}

#[cfg(test)]
mod tests;
