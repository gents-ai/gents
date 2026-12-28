#[cfg(test)]
mod pushdown_tests;
mod recovery;
#[cfg(test)]
mod task_delivery_tests;
use anyhow::{ensure, Context, Result};
#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::request_lifecycle::EnqueuedAgentRequest;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::AgentRequest;
use gents_protocol::trigger_delivery::{FireIdentity, TriggerFire};
use gents_session::request::lifecycle::materialize::{
    refuse_retired_reserved_cause, sign_request, RequestSigner,
};
use gents_session::request::lifecycle::{
    admit_client_request_in_txn, ensure_request_session_in_txn, runtime_publication,
};
#[cfg(feature = "embedded-node")]
use gents_session::request::lifecycle::{
    stage_revoke_execution_preserving_output, stage_supersede_parked_execution,
    RequestTerminalOutcome, TerminalizeResult,
};
use gents_store::config_client::{ConfigApplyTxn, OwnedRowsQuery};
use gents_store::graphql::escape_graphql_string;
#[cfg(any(test, feature = "test-fixtures"))]
pub use recovery::recover_outcomes;
#[cfg(any(test, feature = "test-fixtures"))]
pub use recovery::recover_outcomes_in_txn;
pub use recovery::recover_outcomes_with_access;

#[derive(Clone)]
pub struct PreparedFire {
    pub receipt: TriggerFire,
    pub target_existing: bool,
    pub create_session: bool,
    pub replace_prior: bool,
    pub event_source_generation: Option<serde_json::Value>,
    pub max_fires_per_hour: u32,
}

pub fn fire_key(identity: &FireIdentity) -> String {
    identity.fire_key()
}

pub fn resolve_session_id(
    identity: &FireIdentity,
    target: Option<&str>,
    owned: bool,
    create_missing: bool,
) -> Option<String> {
    match target {
        None => Some(identity.session_id()),
        Some(value) if !value.is_empty() && (owned || create_missing) => Some(value.to_owned()),
        Some(_) => None,
    }
}

/// Lean: `Triggers.FireBudget.decideFire`.
pub fn fire_budget_exhausted(budget: u32, admitted_in_window: usize) -> bool {
    u64::try_from(admitted_in_window).unwrap_or(u64::MAX) >= u64::from(budget)
}

/// A stopped Trigger keeps its arrival cursor, so re-enabling resumes exactly the
/// undelivered documents. Requests admitted before the stop are unaffected.
/// Callers pass the logical `Trigger.trigger_id` (already stripped of any
/// internal tenant-scoping prefix).
pub fn budget_stop_reason(trigger_id: &str, budget: u32) -> String {
    format!(
        "Trigger {trigger_id} admitted its budget of {budget} fires within one hour, so it was disabled. Find out why it fires this often with trigger explain; a Task writing its own event-source collection is the usual cause. Then raise max_fires_per_hour, or wait for the hour to pass, and set enabled to true."
    )
}

impl PreparedFire {
    /// Counts this admitting actor's receipts for the Trigger in the rolling
    /// budget window inside the admission transaction and returns the stop when
    /// that actor's budget is spent (Lean `Triggers.FireBudget.commitActorBudgeted`,
    /// `Triggers.FireBudget.aggregate_actor_window_bound`). A replayed fire
    /// spends nothing. The count is fenced by the receipt's unique
    /// `(owner_did, trigger_id, actor_did, fire_sequence)` ([`stage_fire_receipt`]).
    /// The caller admits nothing on a stop and records it through
    /// [`crate::documents::stop_trigger_for_budget`].
    pub(crate) async fn stage_budget(
        &self,
        txn: &ConfigApplyTxn<'_>,
    ) -> Result<Option<super::MaterializeBudgetExhausted>> {
        let fire = &self.receipt;
        let now = chrono::DateTime::parse_from_rfc3339(&fire.created_at)
            .context("fire receipt has no valid admission time")?
            .with_timezone(&chrono::Utc);
        let cutoff =
            (now - chrono::Duration::hours(1)).to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let owner = escape_graphql_string(&fire.identity.owner_did);
        let logical_trigger_id = fire.identity.logical_trigger_id();
        let trigger_id = escape_graphql_string(logical_trigger_id);
        let actor = escape_graphql_string(fire_sequence_actor(txn, &fire.identity));
        let budget = self.max_fires_per_hour;
        let response = txn
            .execute(&format!(
                "{{ TriggerFire(filter: {{owner_did: {{_eq: \"{owner}\"}}, trigger_id: {{_eq: \"{trigger_id}\"}}, actor_did: {{_eq: \"{actor}\"}}, created_at: {{_gt: \"{cutoff}\"}}}}) {{ _docID }} }}",
            ))
            .await?;
        let admitted = txn
            .documents_owned_by_actor("TriggerFire", &fire_doc_ids(&response)?)
            .await?
            .len();
        if !fire_budget_exhausted(budget, admitted) {
            return Ok(None);
        }
        if fire_is_receipted(txn, fire).await? {
            return Ok(None);
        }
        let reason = budget_stop_reason(logical_trigger_id, budget);
        Ok(Some(super::MaterializeBudgetExhausted { reason }))
    }
}

#[derive(Clone)]
pub struct GoalOutcomeBinding {
    pub owner_did: String,
    pub session_id: String,
    pub assignment_request_id: String,
    pub status: String,
}

pub fn fire_outcome_reason(
    fire: &TriggerFire,
    request_terminal: bool,
    assignment_replaced: bool,
    goal: Option<&GoalOutcomeBinding>,
) -> Option<String> {
    if !fire.emit_outcome {
        return None;
    }
    if fire.goal_id.is_none() || !fire.goal_assignment_applied {
        return request_terminal.then(|| "request_terminal".into());
    }
    if assignment_replaced {
        return Some("superseded".into());
    }
    let goal = goal.filter(|goal| {
        goal.owner_did == fire.identity.owner_did
            && goal.session_id == fire.session_id
            && goal.assignment_request_id == fire.request_id
    })?;
    goal_outcome_settled(&goal.status).then(|| goal.status.clone())
}

/// Lean `Triggers.Durable.goalSettled`: the Goal ended or paused awaiting its
/// user; the fire's outcome records which, once, and the Goal stays
/// resumable.
fn goal_outcome_settled(status: &str) -> bool {
    matches!(
        status,
        "complete" | "blocked" | "budget_limited" | "stopped"
    )
}

async fn observe_goal_outcome_binding(
    txn: &ConfigApplyTxn<'_>,
    fire: &TriggerFire,
) -> Result<Option<GoalOutcomeBinding>> {
    let Some(expected_goal_id) = &fire.goal_id else {
        return Ok(None);
    };
    let current =
        crate::goal::load_canonical_goal_in_txn(txn, &fire.identity.owner_did, &fire.session_id)
            .await?;
    let current_binding = if let Some(goal) = &current {
        crate::goal::assignment_request_id_in_txn(txn, goal)
            .await?
            .map(|assignment_request_id| GoalOutcomeBinding {
                owner_did: goal.node_did.clone(),
                session_id: goal.session_id.clone(),
                assignment_request_id,
                status: goal.status.clone(),
            })
    } else {
        None
    };
    if current
        .as_ref()
        .is_some_and(|goal| &goal.goal_id == expected_goal_id)
        && current_binding
            .as_ref()
            .is_some_and(|binding| binding.assignment_request_id == fire.request_id)
    {
        return Ok(current_binding);
    }
    let response = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, filed_under_session, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::NODE_DID, &fire.identity.owner_did))
                .filter(Filter::eq(fields::SESSION_ID, &fire.session_id))
                .filter(filed_under_session(
                    &fire.identity.owner_did,
                    &fire.session_id,
                ))
                .filter(Filter::eq(fields::REQUEST_ID, &fire.request_id))
                .render(),
        )
        .await?
    };
    let requests = response["data"]["AgentRequest"]
        .as_array()
        .context("Task assignment request query omitted rows")?;
    ensure!(
        requests.len() == 1,
        "Task assignment has no unique physical request in its owner/session"
    );
    let root = requests[0]["_docID"]
        .as_str()
        .context("Task assignment request has no physical identity")?;
    let versions = crate::goal::load_assignment_versions_for_session(
        txn,
        &fire.identity.owner_did,
        &fire.session_id,
    )
    .await?;
    let goals = crate::goal::latest_assignment_goals(&versions)?;
    let retained = goals
        .iter()
        .filter(|goal| {
            &goal.goal_id == expected_goal_id
                && goal.assignment_root_request_doc_id.as_deref() == Some(root)
        })
        .collect::<Vec<_>>();
    ensure!(
        retained.len() <= 1,
        "Task assignment has ambiguous physical Goal history"
    );
    let retained_binding = retained.first().map(|goal| GoalOutcomeBinding {
        owner_did: goal.node_did.clone(),
        session_id: goal.session_id.clone(),
        assignment_request_id: fire.request_id.clone(),
        status: goal.status.clone(),
    });
    ensure!(
        current_binding
            .as_ref()
            .is_none_or(|binding| binding.assignment_request_id != fire.request_id),
        "Task assignment root is reused by a different Goal identity"
    );
    Ok(select_goal_outcome_binding(
        fire,
        retained_binding.as_ref(),
        current_binding.as_ref(),
    ))
}

pub fn select_goal_outcome_binding(
    fire: &TriggerFire,
    retained: Option<&GoalOutcomeBinding>,
    current: Option<&GoalOutcomeBinding>,
) -> Option<GoalOutcomeBinding> {
    let retained = retained.filter(|goal| {
        goal.owner_did == fire.identity.owner_did
            && goal.session_id == fire.session_id
            && goal.assignment_request_id == fire.request_id
    })?;
    if goal_outcome_settled(&retained.status) {
        return Some(retained.clone());
    }
    Some(
        current
            .filter(|goal| {
                goal.owner_did == fire.identity.owner_did && goal.session_id == fire.session_id
            })
            .unwrap_or(retained)
            .clone(),
    )
}

pub fn assignment_replaced(fire: &TriggerFire, binding: Option<&GoalOutcomeBinding>) -> bool {
    fire.goal_assignment_applied
        && binding.is_some_and(|goal| {
            goal.owner_did == fire.identity.owner_did
                && goal.session_id == fire.session_id
                && goal.assignment_request_id != fire.request_id
        })
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn stage_fire_request(
    txn: &ConfigApplyTxn<'_>,
    fire: &TriggerFire,
    request_mutation: &str,
) -> Result<bool> {
    if fire_is_receipted(txn, fire).await? {
        return Ok(false);
    }
    let request = gents_store::test_support::filed_rows_in_txn(txn, request_mutation).await;
    stage_fire_receipt(txn, fire).await?;
    txn.execute(&request).await?;
    Ok(true)
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn stage_fire_receipt(txn: &ConfigApplyTxn<'_>, fire: &TriggerFire) -> Result<bool> {
    if fire_is_receipted(txn, fire).await? {
        return Ok(false);
    }
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn,
        &fire.identity.owner_did,
        &fire.session_id,
    )
    .await?
    .context("fire receipt session is unavailable")?;
    create_fire_receipt(txn, fire, &session.doc_id).await?;
    Ok(true)
}

/// Whether the acting Agent or User already admitted this fire. A receipt
/// someone else filed answers for nobody but its own creator.
async fn fire_is_receipted(txn: &ConfigApplyTxn<'_>, fire: &TriggerFire) -> Result<bool> {
    ensure!(
        gents_documents::event_trigger::outcome_source_allowed(
            &fire.identity.source_collection,
            fire.emit_outcome,
        ),
        "a Task sourced from FireOutcome cannot emit another FireOutcome"
    );
    ensure!(
        fire.fire_key == fire_key(&fire.identity),
        "noncanonical fire identity"
    );
    ensure!(
        fire.request_id == fire.identity.request_id(),
        "noncanonical fire request ID"
    );
    let prior = {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::FIRE_KEY, &fire.fire_key))
                .render(),
        )
        .await?
    };
    let prior = fire_doc_ids(&prior)?;
    Ok(!txn
        .documents_owned_by_actor("TriggerFire", &prior)
        .await?
        .is_empty())
}

fn fire_doc_ids(response: &serde_json::Value) -> Result<Vec<String>> {
    response["data"]["TriggerFire"]
        .as_array()
        .context("fire receipt query omitted rows")?
        .iter()
        .map(|row| {
            Ok(row["_docID"]
                .as_str()
                .context("fire receipt lacks physical identity")?
                .to_owned())
        })
        .collect()
}

/// File the receipt of a fire [`fire_is_receipted`] found unadmitted under
/// the session its request joins.
async fn create_fire_receipt(
    txn: &ConfigApplyTxn<'_>,
    fire: &TriggerFire,
    session_doc_id: &str,
) -> Result<()> {
    let actor = fire_sequence_actor(txn, &fire.identity);
    let mut persisted = fire.clone();
    persisted.identity = fire.persisted_identity();
    let mut input = serde_json::to_value(&persisted)?;
    input["_filed_underID"] = session_doc_id.into();
    input["actor_did"] = actor.into();
    input["fire_sequence"] = next_fire_sequence(txn, &fire.identity, actor).await?.into();
    txn.execute_client_signed_create(
        "mutation($input: TriggerFireMutationInputArg!) { create_TriggerFire(input: $input) { _docID } }",
        &serde_json::json!({"input": input}),
        gents_protocol::schemas::TRIGGER_FIRE,
    )
    .await?;
    Ok(())
}

/// The transaction actor owning this receipt's sequence partition. Managed
/// trigger admission always runs as an explicit Agent DID; anonymous local
/// test transactions fall back to the receipt's `owner_did`.
fn fire_sequence_actor<'a>(txn: &'a ConfigApplyTxn<'_>, identity: &'a FireIdentity) -> &'a str {
    txn.actor_did().unwrap_or(&identity.owner_did)
}

/// One past the highest `fire_sequence` of the receipts the admitting actor
/// created for this Trigger, skipping numbers a receipt naming that actor but
/// created by another already holds. `(owner_did, trigger_id, actor_did, fire_sequence)` is a
/// unique index, so a receipt committed by the same actor after that read
/// aborts this transaction and its owner admits again on a fresh read, while
/// re-targeting the Trigger to another Agent starts a clean sequence under
/// `children` ACP (Lean `Triggers.FireBudget.actor_scoped_sequence_admits_after_retarget`,
/// `Triggers.FireBudget.commitActorBudgeted_preserves_bound`).
async fn next_fire_sequence(
    txn: &ConfigApplyTxn<'_>,
    identity: &FireIdentity,
    actor: &str,
) -> Result<i64> {
    let filter = format!(
        r#"owner_did: {{ _eq: "{}" }}, trigger_id: {{ _eq: "{}" }}, actor_did: {{ _eq: "{}" }}"#,
        escape_graphql_string(&identity.owner_did),
        escape_graphql_string(identity.logical_trigger_id()),
        escape_graphql_string(actor),
    );
    let receipts = txn
        .first_owned_rows(
            OwnedRowsQuery {
                collection: "TriggerFire",
                filter: &filter,
                order: "fire_sequence: DESC",
                fields: "fire_sequence",
            },
            1,
        )
        .await?;
    let sequence = |row: &serde_json::Value| row["fire_sequence"].as_i64();
    let highest = receipts.own.first().and_then(sequence);
    let taken: std::collections::BTreeSet<_> =
        receipts.passed.iter().filter_map(sequence).collect();
    let mut next = match highest {
        Some(highest) => highest
            .checked_add(1)
            .context("fire sequence is exhausted")?,
        None => 0,
    };
    while taken.contains(&next) {
        next = next.checked_add(1).context("fire sequence is exhausted")?;
    }
    Ok(next)
}

pub async fn stage_session_child_relationships(
    txn: &ConfigApplyTxn<'_>,
    collection: &str,
    doc_id: &str,
    session_doc_id: &str,
    agent_did: &str,
) -> Result<()> {
    ensure!(
        matches!(collection, "TriggerFire" | "FireOutcome"),
        "unsupported Task receipt collection"
    );
    txn.add_resource_relationship(collection, doc_id, "parent", "sessions", session_doc_id)
        .await?;
    txn.add_actor_relationship(
        collection,
        doc_id,
        "working_agent",
        &identity::Did::new(agent_did)?,
    )
    .await?;
    Ok(())
}

/// Called in the terminal owner's transaction; an acknowledgement lost after
/// commit cannot extend the chain because recovery reuses the unique outcome key.
pub struct OutcomeStage<'a> {
    pub goal: Option<&'a GoalOutcomeBinding>,
    pub assignment_replaced: bool,
    pub request_terminal: bool,
    pub terminal_state: &'a str,
    pub reason: &'a str,
}

pub async fn stage_outcome(
    txn: &ConfigApplyTxn<'_>,
    fire: &TriggerFire,
    stage: OutcomeStage<'_>,
    now: &str,
) -> Result<bool> {
    let OutcomeStage {
        goal,
        assignment_replaced,
        request_terminal,
        terminal_state,
        reason,
    } = stage;
    let Some(classification) =
        fire_outcome_reason(fire, request_terminal, assignment_replaced, goal)
    else {
        return Ok(false);
    };
    let terminal_state = if classification == "request_terminal" {
        terminal_state
    } else {
        &classification
    };
    let reason = if classification == "superseded" {
        "superseded by a newer Task Goal assignment"
    } else {
        reason
    };
    let handoff_id = fire.outcome_id();
    if outcome_published(txn, fire).await? || !fire_filed_with_its_request(txn, fire).await? {
        return Ok(false);
    }
    ensure!(
        fire.identity.matches_fire_key(&fire.fire_key),
        "noncanonical outcome fire identity"
    );
    let source_handoff_id = fire
        .source_handoff_id
        .as_ref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| anyhow::anyhow!("outcome-enabled fire lacks its source handoff identity"))?;
    let outcome = gents_protocol::trigger_delivery::FireOutcome {
        handoff_id,
        fire_key: fire.fire_key.clone(),
        identity: fire.persisted_identity(),
        request_id: fire.request_id.clone(),
        session_id: fire.session_id.clone(),
        goal_id: fire.goal_id.clone(),
        terminal_state: terminal_state.into(),
        reason: reason.into(),
        source_handoff_id: source_handoff_id.clone(),
        reply_session_id: fire.reply_session_id.clone(),
        shard_id: fire.shard_id.clone(),
        attempt: fire.attempt,
        created_at: now.into(),
    };
    let mut input = serde_json::to_value(&outcome)?;
    let session = gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
        txn,
        &fire.identity.owner_did,
        &fire.session_id,
    )
    .await?
    .context("Task outcome session is unavailable")?;
    input["_filed_underID"] = session.doc_id.clone().into();
    let tenant_id = FireIdentity::parse_fire_key(&fire.fire_key)
        .map(|parsed| parsed.tenant_id().to_owned())
        .unwrap_or_default();
    let readers =
        declared_outcome_readers(txn, &fire.identity.owner_did, &tenant_id, &fire.task_id).await?;
    let response = txn.execute_client_signed_create(
        "mutation($input: FireOutcomeMutationInputArg!) { create_FireOutcome(input: $input) { _docID } }",
        &serde_json::json!({"input": input}),
        gents_protocol::schemas::FIRE_OUTCOME,
    ).await?;
    let doc_id = gents_store::graphql::created_doc_id(&response, "FireOutcome")?;
    stage_session_child_relationships(
        txn,
        "FireOutcome",
        &doc_id,
        &session.doc_id,
        &session.session.agent_did,
    )
    .await?;
    for reader in readers {
        stage_outcome_reader(txn, &doc_id, &reader).await?;
    }
    Ok(true)
}

/// The stage Task's declared `outcome_readers`, read in the publication
/// transaction. An unavailable Task declares nothing, so nothing is granted.
async fn declared_outcome_readers(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    tenant_id: &str,
    task_id: &str,
) -> Result<Vec<String>> {
    let Some(task) =
        gents_documents::read_desired_state_typed_scoped_in_txn::<gents_documents::Task>(
            txn,
            gents_store::collection::Collection::Task,
            owner,
            tenant_id,
            task_id,
        )
        .await
        .context("decoding the outcome's Task")?
    else {
        return Ok(Vec::new());
    };
    Ok(task
        .outcome_readers
        .into_iter()
        .map(|reader| reader.agent_did)
        .collect())
}

/// Lean `Identity.Automation.publishOutcome`: applies one declared `reader`
/// tuple on this FireOutcome, staged in the transaction that creates it.
pub(crate) async fn stage_outcome_reader(
    txn: &ConfigApplyTxn<'_>,
    outcome_doc_id: &str,
    reader_did: &str,
) -> Result<()> {
    txn.add_actor_relationship(
        "FireOutcome",
        outcome_doc_id,
        "reader",
        &identity::Did::new(reader_did)?,
    )
    .await?;
    Ok(())
}

pub const FIRE_FIELDS: &str = "fire_key owner_did trigger_id source_collection source_doc_id task_id request_id session_id goal_id goal_objective goal_token_budget goal_max_infrastructure_retries goal_assignment_applied emit_outcome queued_serial source_handoff_id reply_session_id shard_id attempt created_at";

/// Whether the fire's receipt and the request it names are both filed under the
/// session the receipt names. A receipt filed elsewhere settles nothing there.
async fn fire_filed_with_its_request(txn: &ConfigApplyTxn<'_>, fire: &TriggerFire) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::{agent_request, trigger_fire},
        filed_under_session, Filter, Query, QuerySet, Selection,
    };
    let (owner, session) = (&fire.identity.owner_did, &fire.session_id);
    let receipt = Query::select(Selection::doc_id())
        .filter(filed_under_session(owner, session))
        .filter(Filter::eq(trigger_fire::FIRE_KEY, &fire.fire_key))
        .limit(1);
    let request = Query::select(Selection::doc_id())
        .filter(filed_under_session(owner, session))
        .filter(Filter::eq(agent_request::REQUEST_ID, &fire.request_id))
        .limit(1);
    let response = txn
        .run(&QuerySet::new().plain(&receipt).plain(&request).render())
        .await?;
    ["TriggerFire", "AgentRequest"]
        .into_iter()
        .map(|collection| {
            Ok(!response["data"][collection]
                .as_array()
                .context("Task outcome binding query omitted rows")?
                .is_empty())
        })
        .try_fold(true, |all, filed: Result<bool>| Ok(all && filed?))
}

async fn outcome_published(txn: &ConfigApplyTxn<'_>, fire: &TriggerFire) -> Result<bool> {
    let response = {
        use gents_protocol::document_query::{
            fields::fire_outcome as fields, filed_under_session, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(Selection::new().field(fields::HANDOFF_ID))
                .filter(filed_under_session(
                    &fire.identity.owner_did,
                    &fire.session_id,
                ))
                .filter(Filter::eq(fields::HANDOFF_ID, fire.outcome_id()))
                .render(),
        )
        .await?
    };
    Ok(!response["data"]["FireOutcome"]
        .as_array()
        .context("Task outcome query omitted rows")?
        .is_empty())
}

pub(crate) async fn publish_request_outcome(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    session_id: &str,
    request_id: &str,
    terminal_state: RequestLifecycleState,
    reason: &str,
    now: &str,
) -> Result<()> {
    let response = {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, filed_under_session, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(Selection::owned(FIRE_FIELDS))
                .filter(Filter::eq(fields::OWNER_DID, owner))
                .filter(filed_under_session(owner, session_id))
                .filter(Filter::eq(fields::REQUEST_ID, request_id))
                .render(),
        )
        .await?
    };
    let rows: Vec<TriggerFire> = serde_json::from_value(response["data"]["TriggerFire"].clone())?;
    for fire in rows {
        let stage = OutcomeStage {
            goal: None,
            assignment_replaced: false,
            request_terminal: true,
            terminal_state: terminal_state.as_str(),
            reason,
        };
        stage_outcome(txn, &fire, stage, now).await?;
    }
    Ok(())
}

pub(crate) async fn publish_goal_outcomes(
    txn: &ConfigApplyTxn<'_>,
    owner: &str,
    session_id: &str,
    goal_id: &str,
    reason: &str,
    now: &str,
) -> Result<()> {
    let response = {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, filed_under_session, Filter, Query, Selection,
        };
        txn.run(
            &Query::select(Selection::owned(FIRE_FIELDS))
                .filter(Filter::eq(fields::OWNER_DID, owner))
                .filter(filed_under_session(owner, session_id))
                .filter(Filter::eq(fields::GOAL_ID, goal_id))
                .render(),
        )
        .await?
    };
    let rows: Vec<TriggerFire> = serde_json::from_value(response["data"]["TriggerFire"].clone())?;
    for fire in rows {
        if outcome_published(txn, &fire).await? {
            continue;
        }
        let binding = observe_goal_outcome_binding(txn, &fire).await?;
        stage_outcome(
            txn,
            &fire,
            OutcomeStage {
                goal: binding.as_ref(),
                assignment_replaced: assignment_replaced(&fire, binding.as_ref()),
                request_terminal: false,
                terminal_state: "",
                reason,
            },
            now,
        )
        .await?;
    }
    Ok(())
}

pub fn task_fire_key(identity: &gents_protocol::trigger_delivery::FireIdentity) -> String {
    fire_key(identity)
}

pub struct TaskDeliveryAdmission {
    pub request: EnqueuedAgentRequest,
    pub duplicate: bool,
}

pub async fn write_task_delivery(
    access: &gents_store::config_client::ConfigAccess,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    continue_existing: bool,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<TaskDeliveryAdmission> {
    #[cfg(feature = "embedded-node")]
    let _trigger_guard = match access {
        gents_store::config_client::ConfigAccess::Local(local) => Some(
            gents_documents::lock_trigger_delivery(
                local.node(),
                &fire.identity.owner_did,
                &fire.identity.trigger_id,
            )
            .await,
        ),
        _ => None,
    };
    access
        .transact_write("lifecycle.admit_task_delivery", |txn| {
            Box::pin(async move { stage_task_delivery(txn, fire, continue_existing, create).await })
        })
        .await
}

#[cfg(feature = "embedded-node")]
pub async fn write_task_delivery_local(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: ::identity::Did,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    continue_existing: bool,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<TaskDeliveryAdmission> {
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), actor);
    write_task_delivery(&access, fire, continue_existing, create).await
}

#[cfg(feature = "embedded-node")]
pub async fn write_trigger_delivery_with_identity(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: ::identity::Did,
    prepared: &PreparedFire,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    identity: Option<&dyn gents_store::identity::NodeIdentity>,
) -> Result<TaskDeliveryAdmission> {
    Ok(admit_trigger_delivery(node, actor, prepared, create, identity).await??)
}

#[cfg(feature = "embedded-node")]
pub async fn admit_trigger_delivery(
    node: &std::sync::Arc<EmbeddedNode>,
    actor: ::identity::Did,
    prepared: &PreparedFire,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    identity: Option<&dyn gents_store::identity::NodeIdentity>,
) -> Result<std::result::Result<TaskDeliveryAdmission, super::MaterializeBudgetExhausted>> {
    let identity = identity.context("trigger delivery requires a managed Agent identity")?;
    let access = gents_store::config_client::ConfigAccess::local_managed_agent(
        node.clone(),
        actor,
        identity,
    )?;
    // Drop the trigger gate before stop_trigger_for_budget acquires it.
    let admitted = {
        let _trigger_guard = gents_documents::lock_trigger_delivery(
            node,
            &prepared.receipt.identity.owner_did,
            &prepared.receipt.identity.trigger_id,
        )
        .await;
        access
            .transact_write("lifecycle.admit_trigger_delivery", |txn| {
                Box::pin(async move {
                    if let Some(stop) = prepared.stage_budget(txn).await? {
                        return Ok::<_, anyhow::Error>(Err(stop));
                    }
                    let fresh = !fire_is_receipted(txn, &prepared.receipt).await?;
                    let mut create = create.clone();
                    if fresh {
                        if prepared.target_existing && prepared.receipt.goal_id.is_none() {
                            create.input = crate::goal::prepare_goal_input_in_txn(
                                txn,
                                &create.node_did,
                                &create.session_id,
                                &create.agent_did,
                                Some(&create.requester_did),
                                create.input,
                            )
                            .await?;
                        }
                        sign_request(&mut create, RequestSigner::Identity(identity)).await?;
                    }
                    let admitted = stage_task_delivery_with_receipt(
                        txn,
                        &prepared.receipt,
                        prepared.target_existing,
                        prepared.create_session,
                        &create,
                        fresh,
                        prepared.event_source_generation.as_ref(),
                    )
                    .await?;
                    if prepared.replace_prior && !admitted.duplicate {
                        supersede_trigger_requests_in_txn(
                            txn,
                            &prepared.receipt.identity.owner_did,
                            prepared.receipt.identity.logical_trigger_id(),
                            Some(&prepared.receipt.request_id),
                        )
                        .await?;
                    }
                    Ok(Ok(admitted))
                })
            })
            .await?
    };
    match admitted {
        Ok(admitted) => Ok(Ok(admitted)),
        Err(stop) => {
            gents_documents::stop_trigger_for_budget(
                node,
                &prepared.receipt.identity.owner_did,
                &prepared.receipt.identity.trigger_id,
                &stop.reason,
            )
            .await?;
            Ok(Err(stop))
        }
    }
}

#[doc(hidden)]
#[cfg(feature = "embedded-node")]
pub async fn supersede_trigger_requests_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    owner: &str,
    trigger_id: &str,
    excluded_request_id: Option<&str>,
) -> Result<usize> {
    use gents_protocol::document_query::{
        fields::agent_request as fields, Filter, Input, Query, Selection, Update,
    };
    let now = chrono::Utc::now().to_rfc3339();
    let scope = Filter::eq(fields::NODE_DID, owner)
        .and(Filter::eq(fields::CAUSED_BY_TRIGGER_ID, trigger_id));
    let scope = match txn.actor_did() {
        Some(actor) => scope.and(Filter::eq(fields::AGENT_DID, actor)),
        None => scope,
    };
    let scope = match excluded_request_id {
        Some(id) => scope.and(Filter::ne(fields::REQUEST_ID, id)),
        None => scope,
    };
    // Each fire filed its request as this actor. A request another creator
    // filed under the Trigger's name is neither settled nor waited for.
    let mut own = txn
        .run(
            &Query::select(Selection::doc_id())
                .filter(scope.clone())
                .filter(Filter::any_of(
                    fields::LIFECYCLE_STATE,
                    RequestLifecycleState::unsettled_execution()
                        .chain([
                            RequestLifecycleState::Pending,
                            RequestLifecycleState::WorkspaceBindingPending,
                        ])
                        .map(RequestLifecycleState::as_str),
                ))
                .render(),
        )
        .await?;
    txn.retain_rows_owned_by_actor(&mut own, "AgentRequest")
        .await?;
    let own: Vec<&str> = own["data"]["AgentRequest"]
        .as_array()
        .context("supersession omitted the actor's requests")?
        .iter()
        .filter_map(|row| row["_docID"].as_str())
        .collect();
    if own.is_empty() {
        return Ok(0);
    }
    let scope = scope.and(Filter::any_of(fields::DOC_ID, own));
    let pending_sources = [
        RequestLifecycleState::Pending,
        RequestLifecycleState::WorkspaceBindingPending,
    ]
    .into_iter()
    .map(|source| {
        source
            .transition_to(RequestLifecycleState::Superseded)
            .map(|transition| transition.from().as_str())
    })
    .collect::<Result<Vec<_>, _>>()?;
    let mutation = Update::matching(
        scope
            .clone()
            .and(Filter::any_of(fields::LIFECYCLE_STATE, pending_sources)),
        Input::new()
            .set(
                fields::LIFECYCLE_STATE,
                RequestLifecycleState::Superseded.as_str(),
            )
            .set(fields::TERMINALIZED_AT, now.as_str())
            .set(fields::TERMINAL_REDRIVE_ATTEMPTS, 0_i32),
    )
    .returning(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::SESSION_ID)
            .field(fields::WORKSPACE_ID)
            .field(fields::WORKSPACE_OWNER_NODE_DID),
    )
    .render();
    let response = txn.run(&mutation).await?;
    let pending = response["data"]["update_AgentRequest"]
        .as_array()
        .context("supersession omitted pending requests")?;
    for row in pending {
        gents_session::request::workspace_binding::release_terminal_writer_binding(txn, row)
            .await?;
        publish_request_outcome(
            txn,
            owner,
            row["session_id"]
                .as_str()
                .context("superseded request lacks its session")?,
            row["request_id"]
                .as_str()
                .context("superseded request lacks ID")?,
            RequestLifecycleState::Superseded,
            "newer trigger fire",
            &now,
        )
        .await?;
    }
    let query = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_ID)
            .field(fields::NODE_DID)
            .field(fields::REQUESTER_DID)
            .field(fields::AGENT_DID)
            .field(fields::SESSION_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::EXECUTION_GENERATION)
            .field(fields::EXECUTION_LEASE_EXPIRES_AT),
    )
    .filter(scope.and(Filter::any_of(
        fields::LIFECYCLE_STATE,
        RequestLifecycleState::unsettled_execution().map(RequestLifecycleState::as_str),
    )))
    .render();
    let response = txn.run(&query).await?;
    let active: Vec<gents_protocol::row::AgentRequestRow> =
        serde_json::from_value(response["data"]["AgentRequest"].clone())?;
    for row in &active {
        let reason = "superseded by a newer trigger fire";
        let settled = if row.lifecycle_state == Some(RequestLifecycleState::WaitingForBackend) {
            stage_supersede_parked_execution(txn, row, reason).await?
        } else {
            stage_revoke_execution_preserving_output(
                txn,
                row,
                RequestTerminalOutcome::Superseded,
                reason,
            )
            .await?
        };
        anyhow::ensure!(
            settled == TerminalizeResult::Won,
            "execution changed during atomic trigger supersession",
        );
    }
    Ok(pending.len() + active.len())
}

/// Transaction-level production trigger/task admission entrypoint: validates
/// the receipt, reserves/joins the session, files the `TriggerFire` receipt,
/// publishes the signed `AgentRequest`, and stages session-child relationships
/// atomically in `txn`.
pub async fn stage_task_delivery_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    continue_existing: bool,
    create_session: bool,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<TaskDeliveryAdmission> {
    let fresh = !fire_is_receipted(txn, fire).await?;
    stage_task_delivery_with_receipt(
        txn,
        fire,
        continue_existing,
        create_session,
        create,
        fresh,
        None,
    )
    .await
}

async fn stage_task_delivery(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    continue_existing: bool,
    create: &gents_protocol::request_admission::AgentRequestCreate,
) -> Result<TaskDeliveryAdmission> {
    stage_task_delivery_in_txn(txn, fire, continue_existing, false, create).await
}

async fn stage_task_delivery_with_receipt(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    fire: &gents_protocol::trigger_delivery::TriggerFire,
    continue_existing: bool,
    create_session: bool,
    create: &gents_protocol::request_admission::AgentRequestCreate,
    fresh: bool,
    expected_event_source: Option<&serde_json::Value>,
) -> Result<TaskDeliveryAdmission> {
    if fresh {
        if create.caused_by_trigger_kind.as_deref() == Some("event") || fire.queued_serial {
            anyhow::ensure!(
                create.caused_by_trigger_id.as_deref() == Some(fire.identity.logical_trigger_id()),
                "request and receipt trigger identity disagree"
            );
        }
        if create.caused_by_trigger_kind.as_deref() == Some("event") {
            #[cfg(feature = "embedded-node")]
            {
                let generation = expected_event_source
                    .context("event source generation is required for admission")?;
                gents_documents::event_consumer::validate_event_admission(txn, fire, generation)
                    .await?;
            }
            #[cfg(not(feature = "embedded-node"))]
            {
                let _ = expected_event_source;
                anyhow::bail!("event trigger admission requires embedded node");
            }
        }
        anyhow::ensure!(
            create.node_did == fire.identity.owner_did
                && create.request_id == fire.request_id
                && create.session_id == fire.session_id,
            "Task receipt and signed request identity disagree"
        );
        anyhow::ensure!(
            !fire.goal_assignment_applied,
            "a Task admission cannot apply its Goal assignment"
        );
        anyhow::ensure!(
            !fire.emit_outcome
                || fire
                    .source_handoff_id
                    .as_deref()
                    .is_some_and(|id| !id.trim().is_empty()),
            "outcome-enabled Task requires its source handoff identity"
        );
        match &fire.goal_id {
            Some(goal_id) => {
                crate::goal::validate_task_goal_identity_in_txn(
                    txn,
                    &create.node_did,
                    &create.session_id,
                    goal_id,
                    create.input.goal_assignment.as_ref(),
                )
                .await?;
                anyhow::ensure!(
                    fire.goal_objective
                        .as_deref()
                        .is_some_and(|objective| !objective.trim().is_empty()),
                    "Goal-backed Task requires an objective"
                );
                anyhow::ensure!(
                    fire.goal_token_budget.is_none_or(|budget| budget > 0),
                    "Task Goal budget must be positive"
                );
                anyhow::ensure!(
                    fire.goal_max_infrastructure_retries
                        .is_none_or(|retries| retries >= 0),
                    "Task Goal infrastructure retry limit must not be negative"
                );
            }
            None => anyhow::ensure!(
                fire.goal_objective.is_none()
                    && fire.goal_token_budget.is_none()
                    && fire.goal_max_infrastructure_retries.is_none(),
                "ordinary Task receipt cannot declare a Goal assignment"
            ),
        }
        let manual_label = create.caused_by_trigger_kind.as_deref() == Some("manual")
            && create.caused_by_trigger_id.is_none()
            && fire.identity.source_collection == "Task"
            && fire
                .identity
                .trigger_id
                .starts_with(&format!("manual:{}:", fire.task_id));
        let session = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
            txn,
            &create.node_did,
            &create.session_id,
            Some(create.requester_did.as_str()),
        )
        .await?;
        if continue_existing {
            anyhow::ensure!(
                resolve_session_id(
                    &fire.identity,
                    Some(&create.session_id),
                    session.is_some(),
                    create_session,
                )
                .is_some(),
                "Task target session is missing or belongs to another owner"
            );
        } else {
            anyhow::ensure!(
                manual_label
                    || resolve_session_id(&fire.identity, None, false, false).as_deref()
                        == Some(fire.session_id.as_str()),
                "new Task session must derive from its fire identity"
            );
        }
        if let Some(session) = session {
            anyhow::ensure!(
                session.session.agent_did == create.agent_did,
                "Task target session has a different agent"
            );
            anyhow::ensure!(
                session.session.closed_at.is_none(),
                "Task target session is closed"
            );
        }
        if create.admission.kind
            == gents_protocol::request_admission::AgentRequestAdmissionKind::Client
        {
            refuse_retired_reserved_cause(create)?;
            let actor = txn
                .actor_did()
                .context("client Task admission requires its signer")?
                .to_owned();
            let (session, _, _) = ensure_request_session_in_txn(txn, create, &actor).await?;
            create_fire_receipt(txn, fire, &session).await?;
            admit_client_request_in_txn(txn, create, &[], &actor).await?;
        } else {
            refuse_retired_reserved_cause(create)?;
            let reserved = runtime_publication::reserve(txn, create).await?;
            create_fire_receipt(txn, fire, &reserved.session_doc_id).await?;
            runtime_publication::publish_reserved(txn, create, &reserved).await?;
        }
    }
    let query = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, Filter, Query, Selection,
        };
        Query::select(Selection::owned(gents_protocol::row::AGENT_REQUEST_FIELDS))
            .filter(Filter::eq(fields::NODE_DID, &fire.identity.owner_did))
            .filter(Filter::eq(fields::REQUEST_ID, &fire.request_id))
            .render()
    };
    // The receipt is this actor's own, and it filed the request with it.
    let mut response = txn.run(&query).await?;
    txn.retain_rows_owned_by_actor(&mut response, "AgentRequest")
        .await?;
    let rows = response
        .pointer("/data/AgentRequest")
        .and_then(serde_json::Value::as_array)
        .context("admitted request query omitted rows")?;
    anyhow::ensure!(
        rows.len() == 1,
        "fire receipt requires exactly one admitted request"
    );
    let session_id = rows[0]["session_id"]
        .as_str()
        .context("admitted request lacks session ID")?;
    anyhow::ensure!(
        !fresh || session_id == fire.session_id,
        "admitted request changed its fire's session"
    );
    if fresh {
        let request = AgentRequest::try_from(serde_json::from_value::<
            gents_protocol::row::AgentRequestRow,
        >(rows[0].clone())?)?;
        let session = gents_store::config_client::agent_session::load_agent_session_row_in_txn(
            txn,
            &request.node_did,
            &request.session_id,
            request.requester_did.as_deref(),
        )
        .await?
        .context("Task receipt session is unavailable")?;
        let query = {
            use gents_protocol::document_query::{
                fields::trigger_fire as fields, Filter, Query, Selection,
            };
            Query::select(Selection::doc_id())
                .filter(Filter::eq(fields::FIRE_KEY, &fire.fire_key))
                .filter(Filter::eq(fields::FILED_UNDER_ID, &session.doc_id))
                .limit(2)
                .render()
        };
        let receipt = txn.run(&query).await?;
        let rows = receipt["data"]["TriggerFire"]
            .as_array()
            .context("Task receipt query omitted rows")?;
        let [receipt] = rows.as_slice() else {
            anyhow::bail!("Task receipt is missing or ambiguous")
        };
        let doc_id = receipt["_docID"]
            .as_str()
            .context("Task receipt lacks physical ID")?;
        stage_session_child_relationships(
            txn,
            "TriggerFire",
            doc_id,
            &session.doc_id,
            &request.agent_did,
        )
        .await?;
    }
    Ok(TaskDeliveryAdmission {
        duplicate: !fresh,
        request: EnqueuedAgentRequest {
            doc_id: rows[0]["_docID"]
                .as_str()
                .context("admitted request lacks document ID")?
                .into(),
            request_id: fire.request_id.clone(),
            session_id: session_id.into(),
        },
    })
}

#[cfg(test)]
mod session_permission_tests;
