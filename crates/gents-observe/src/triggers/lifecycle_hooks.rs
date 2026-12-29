//! Triggers at the lifecycle hook points. Triggers are core, so their writes
//! are core operations a hook requests; the hook itself only reads and decides.

use std::sync::Arc;

use anyhow::Context;
use serde::Deserialize;
use serde_json::Value;

use super::engine::durable::{publish_goal_outcomes, stage_outcome, OutcomeStage, FIRE_FIELDS};
use gents_protocol::session::FILED_UNDER_ID;
use gents_protocol::trigger_delivery::TriggerFire;
use gents_session::request::hooks::effect::{CoreOp, Effect, Manifest, Row};
use gents_session::request::hooks::hook::{Hook, Outcome, Query};
use gents_session::request::hooks::registry::{
    CoreOperation, OperationContext, Registry, RequestTerminal,
};
use gents_store::config_client::ConfigApplyTxn;

pub(crate) const PUBLISH_FIRE_OUTCOME: &str = "trigger.fire_outcome.publish";
pub(crate) const SETTLE_GOAL_OUTCOMES: &str = "trigger.goal_outcomes.settle";
pub(crate) const APPLY_GOAL_ASSIGNMENT: &str = "trigger.goal_assignment.apply";

/// One request has one Task fire receipt; the bound leaves room for the
/// duplicates the publication itself tolerates.
const FIRES_PER_REQUEST: usize = 8;

/// `request.terminal.stage`: a terminal request publishes the outcome of the
/// Task fire that admitted it.
struct RequestOutcome {
    manifest: Manifest,
}

impl Hook<RequestTerminal> for RequestOutcome {
    type Value = ();

    fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    fn reads(&self, event: &RequestTerminal) -> Vec<Query> {
        vec![Query::select("TriggerFire", FIRE_FIELDS)
            .eq(FILED_UNDER_ID, event.session_doc_id.clone())
            .eq("request_id", event.request_id.clone())]
    }

    fn decide(&self, event: &RequestTerminal, rows: &[Vec<Row>]) -> Outcome<()> {
        let [fires] = rows else {
            return Outcome::Refuse("Task fire receipts were not shown".into());
        };
        Outcome::effects(
            fires
                .iter()
                .map(|fire| {
                    Effect::Core(CoreOp::new(
                        PUBLISH_FIRE_OUTCOME,
                        serde_json::json!({
                            "fire": fire.value,
                            "terminal_state": event.state.as_str(),
                            "reason": event.reason,
                            "at": event.at,
                        }),
                    ))
                })
                .collect(),
        )
    }
}

#[derive(Deserialize)]
struct PublishFireOutcome {
    fire: Value,
    terminal_state: String,
    reason: String,
    at: String,
}

/// Publishes the FireOutcome of one fire whose request is terminal. Inert for
/// a fire that emits no outcome or whose outcome is already published.
struct PublishFireOutcomeOperation;

#[async_trait::async_trait]
impl CoreOperation for PublishFireOutcomeOperation {
    fn name(&self) -> &'static str {
        PUBLISH_FIRE_OUTCOME
    }

    async fn perform(
        &self,
        txn: &ConfigApplyTxn<'_>,
        _context: OperationContext<'_>,
        args: &Value,
    ) -> anyhow::Result<()> {
        let mut args = PublishFireOutcome::deserialize(args)
            .context("decoding the fire outcome publication")?;
        if let Some(fire) = args.fire.as_object_mut() {
            fire.remove("_docID");
        }
        let fire = match serde_json::from_value::<TriggerFire>(args.fire) {
            Ok(fire) if fire.identity.matches_fire_key(&fire.fire_key) => fire,
            Ok(fire) => {
                tracing::warn!(fire_key = %fire.fire_key, "leaving out a Task fire whose key is not its identity's");
                return Ok(());
            }
            Err(error) => {
                tracing::warn!(%error, "leaving out an undecodable Task fire");
                return Ok(());
            }
        };
        stage_outcome(
            txn,
            &fire,
            OutcomeStage {
                goal: None,
                assignment_replaced: false,
                request_terminal: true,
                terminal_state: &args.terminal_state,
                reason: &args.reason,
            },
            &args.at,
        )
        .await?;
        Ok(())
    }
}

#[derive(Deserialize)]
struct SettleGoalOutcomes {
    owner_did: String,
    session_id: String,
    goal_id: String,
    reason: String,
    at: String,
}

/// Publishes the outcome of every fire assigned to a Goal whose status ended
/// the assignment. Requested by the Goals plugin after it changes a Goal.
struct SettleGoalOutcomesOperation;

#[async_trait::async_trait]
impl CoreOperation for SettleGoalOutcomesOperation {
    fn name(&self) -> &'static str {
        SETTLE_GOAL_OUTCOMES
    }

    async fn perform(
        &self,
        txn: &ConfigApplyTxn<'_>,
        _context: OperationContext<'_>,
        args: &Value,
    ) -> anyhow::Result<()> {
        let args = SettleGoalOutcomes::deserialize(args)
            .context("decoding the Goal outcome settlement")?;
        publish_goal_outcomes(
            txn,
            &args.owner_did,
            &args.session_id,
            &args.goal_id,
            &args.reason,
            &args.at,
        )
        .await
    }
}

/// The effect a plugin returns to have core settle a Goal's fire outcomes.
pub(crate) fn settle_goal_outcomes(
    owner_did: &str,
    session_id: &str,
    goal_id: &str,
    reason: &str,
    at: &str,
) -> Effect {
    Effect::Core(CoreOp::new(
        SETTLE_GOAL_OUTCOMES,
        serde_json::json!({
            "owner_did": owner_did,
            "session_id": session_id,
            "goal_id": goal_id,
            "reason": reason,
            "at": at,
        }),
    ))
}

#[derive(Deserialize)]
struct ApplyGoalAssignment {
    fire_doc_id: String,
}

/// Marks a Task fire's Goal assignment applied (Lean
/// `Hooks.GoalTask.TaskOp.assignmentApplied`). The flag is a TriggerFire
/// field, so core writes it when the Goals plugin applies the assignment.
struct ApplyGoalAssignmentOperation;

#[async_trait::async_trait]
impl CoreOperation for ApplyGoalAssignmentOperation {
    fn name(&self) -> &'static str {
        APPLY_GOAL_ASSIGNMENT
    }

    async fn perform(
        &self,
        txn: &ConfigApplyTxn<'_>,
        _context: OperationContext<'_>,
        args: &Value,
    ) -> anyhow::Result<()> {
        use gents_protocol::document_query::{
            fields::trigger_fire as fields, Filter, Input, Update,
        };
        let args = ApplyGoalAssignment::deserialize(args)
            .context("decoding the Goal assignment application")?;
        let rendered = Update::matching(
            Filter::eq(fields::DOC_ID, &args.fire_doc_id),
            Input::new().set(fields::GOAL_ASSIGNMENT_APPLIED, true),
        )
        .render();
        txn.run(&rendered).await?;
        Ok(())
    }
}

/// The effect a plugin returns to have core mark a fire's Goal assignment
/// applied.
pub(crate) fn apply_goal_assignment(fire_doc_id: &str) -> Effect {
    Effect::Core(CoreOp::new(
        APPLY_GOAL_ASSIGNMENT,
        serde_json::json!({ "fire_doc_id": fire_doc_id }),
    ))
}

pub fn register(registry: &mut Registry) {
    registry.request_terminal.push(Arc::new(RequestOutcome {
        manifest: Manifest {
            name: "triggers",
            owns: Vec::new(),
            bound: FIRES_PER_REQUEST,
            history: Vec::new(),
        },
    }));
    registry
        .operations
        .push(Arc::new(PublishFireOutcomeOperation));
    registry
        .operations
        .push(Arc::new(SettleGoalOutcomesOperation));
    registry
        .operations
        .push(Arc::new(ApplyGoalAssignmentOperation));
}

#[cfg(test)]
mod tests {
    use gents_session::request::lifecycle::RequestTerminalOutcome;
    use gents_session::test_support::{file_row, AgentHome, ClaimedRequest, Stage};
    use serde_json::json;

    /// A foreign fire that names the request but does not decode leaves its
    /// terminal committed and the outcome of its own fire published.
    #[nuclei::test]
    async fn a_foreign_fire_leaves_the_terminal_and_its_outcome_alone() {
        let home = AgentHome::start_with(
            "foreign-fire-terminal",
            crate::lifecycle_hooks::composition(),
        )
        .await;
        let node_did = home.node_did();
        let id = gents_protocol::trigger_delivery::FireIdentity::schedule(
            node_did,
            "nightly",
            "occurrence",
        );
        let mut request = ClaimedRequest::client_signed(&home, &home.binding)
            .ids(&id.request_id(), &id.session_id())
            .drive(Stage::Executing)
            .await;
        let kind = ("TriggerFire", gents_protocol::schemas::TRIGGER_FIRE);
        let foreign = json!({
            "fire_key": "foreign", "owner_did": node_did, "emit_outcome": true,
            "request_id": id.request_id(), "session_id": id.session_id(),
            "created_at": "2026-10-01T00:00:00Z",
        });
        file_row(
            &home.user_access,
            node_did,
            "foreign-session",
            home.agent_did(),
            kind,
            foreign,
        )
        .await;
        let own = json!({
            "fire_key": id.fire_key(), "owner_did": node_did, "trigger_id": id.trigger_id,
            "source_collection": id.source_collection, "source_doc_id": id.source_doc_id,
            "task_id": "task-1", "request_id": id.request_id(), "session_id": id.session_id(),
            "goal_assignment_applied": false, "emit_outcome": true, "queued_serial": false,
            "source_handoff_id": "handoff", "created_at": "2026-10-01T00:00:00Z",
        });
        let own = gents_protocol::graphql::graphql_input_literal(&own).unwrap();
        let own = gents_store::test_support::filed_rows_as(
            &home.agent_access,
            &format!("mutation {{ create_TriggerFire(input: {own}) {{ _docID }} }}"),
        )
        .await;
        home.agent_access
            .write("test.own_fire", &own)
            .await
            .unwrap();

        request
            .lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Failed,
                gents_protocol::output::TerminalOutput::NoMessage,
                Some("the provider refused"),
            )
            .await
            .unwrap();

        let read = home
            .agent_access
            .execute(&format!(
                r#"{{ AgentRequest(docID: "{}") {{ lifecycle_state }} FireOutcome {{ fire_key terminal_state }} }}"#,
                request.doc_id
            ))
            .await
            .unwrap();
        assert_eq!(
            read["data"]["AgentRequest"],
            json!([{ "lifecycle_state": "failed" }])
        );
        assert_eq!(
            read["data"]["FireOutcome"],
            json!([{ "fire_key": id.fire_key(), "terminal_state": "failed" }])
        );
        let owed = gents_store::config_client::ConfigAccess::local_as(
            home.node.clone(),
            node_did.parse().unwrap(),
        )
        .execute("{ OwedDelivery { _docID } }")
        .await
        .unwrap();
        assert_eq!(
            owed["data"]["OwedDelivery"].as_array().map(Vec::len),
            Some(0)
        );
        home.node.shutdown().await.expect("node shutdown");
    }
}
