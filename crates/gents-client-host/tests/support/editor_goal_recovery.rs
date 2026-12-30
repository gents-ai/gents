use anyhow::{ensure, Context, Result};
use gents_inference::test_support::scripted_backend::{StreamChunk, StreamResponse, StreamScript};
use gents_protocol::{request_lifecycle::RequestLifecycleState, row::AgentRequestRow};
use gents_store::config_client::ConfigAccess;
use gents_store::test_support::snapshot_reader::SnapshotReader;
use serde_json::{json, Value};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

pub const TITLE: &str = "Recover blocked and limited goals";
pub const DRAFT: &str = "Keep this unsent goal follow-up";
pub const CAPTURED: &str = "unsent goal recovery context\n";
pub const RESUMING: &str = "Recovered goal";
pub const WRAPUP: &str = "Budget wrap-up completed.";
pub const BLOCKED_REASON: &str = "The fixture dependency remains unavailable.";

/// Releases the resumed Goal reply the provider holds.
pub const GATE: &str = "goal-recovery";

#[derive(Default)]
pub struct Provider {
    attempts: AtomicUsize,
}

impl Provider {
    pub fn reply(&self, request: &Value) -> Option<StreamResponse> {
        if !is_goal_input(request) {
            return Some(StreamResponse::text(TITLE));
        }
        // Finish the turn that reported the blocker. The quota error belongs
        // to the next request, after the user explicitly resumes the Goal.
        if request["messages"]
            .as_array()?
            .last()
            .is_some_and(|message| {
                message["role"] == "tool" && message["tool_call_id"] == "goal-blocked-report"
            })
        {
            return Some(StreamResponse::text(BLOCKED_REASON));
        }
        match self.attempts.fetch_add(1, Ordering::SeqCst) {
            0 => None,
            1 => Some(StreamResponse::tool_call(
                "goal-blocked-report",
                "goal",
                json!({
                    "argv": ["update"],
                    "options": {"status":"blocked", "reason":BLOCKED_REASON}
                })
                .to_string(),
            )),
            2 => Some(StreamResponse::status(
                axum::http::StatusCode::TOO_MANY_REQUESTS.as_u16(),
                json!({"error":{"type":"insufficient_quota", "code":"insufficient_quota", "message":"Your monthly usage limit has been reached."}}).to_string(),
            )),
            3 => Some(StreamResponse::Stream(
                StreamScript::paused(GATE, [RESUMING])
                    .then(vec![StreamChunk::text(" and finished.")]),
            )),
            4.. => Some(StreamResponse::text(WRAPUP)),
        }
    }
}

pub async fn enable_goal_updates(access: &ConfigAccess, node: &str, agent: &str) -> Result<()> {
    use gents_documents::{
        apply_desired_state_plan, load_agent_context_and_tools_in_txn, DesiredStateApplyDocument,
        DesiredStateApplyPlan,
    };
    use gents_store::collection::Collection;

    access
        .transact_write("test.editor.goal_updates", |txn| {
            Box::pin(async move {
                let (_, tools) = load_agent_context_and_tools_in_txn(txn, node, agent).await?;
                let mut tools = tools.context("fixture agent tools")?;
                tools
                    .built_ins
                    .get_or_insert_with(Default::default)
                    .enable_goal_tools = Some(true);
                let value = serde_json::to_value(tools)?;
                let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                    collection: Collection::Tools,
                    add: value.clone(),
                    update: value,
                }])?;
                apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await?;
                Ok(())
            })
        })
        .await
}

pub async fn wait_for_source_blocked(
    access: &ConfigAccess,
    node: &str,
    session: &str,
) -> Result<Value> {
    let node = gents_store::graphql::escape_graphql_string(node);
    let session = gents_store::graphql::escape_graphql_string(session);
    let query = format!(
        r#"{{
            Goal(filter: {{node_did: {{_eq: "{node}"}}, session_id: {{_eq: "{session}"}}}}) {{ {} }}
            AgentRequest(filter: {{node_did: {{_eq: "{node}"}}, session_id: {{_eq: "{session}"}}, purpose: {{_eq: "normal"}}}}) {{ {} }}
        }}"#,
        gents_protocol::goal::GOAL_FIELDS,
        gents::SIGNED_REQUEST_FIELDS,
    );
    let mut goals_changed = access.subscribe_changes("Goal").await;
    let mut requests_changed = access.subscribe_changes("AgentRequest").await;
    nuclei::time::timeout(Duration::from_secs(30), async {
        loop {
            let value = access.execute(&query).await?;
            let settled = value["data"]["Goal"].as_array().is_some_and(|goals| {
                goals.len() == 1
                    && goals[0]["status"] == "blocked"
                    && goals[0]["blocked_reason"] == BLOCKED_REASON
            }) && value["data"]["AgentRequest"]
                .as_array()
                .is_some_and(|requests| {
                    !requests.is_empty()
                        && requests
                            .iter()
                            .all(|row| row["lifecycle_state"] == "completed")
                });
            if settled {
                return Ok::<_, anyhow::Error>(value);
            }
            nuclei::select! {
                _ = goals_changed.recv() => {}
                _ = requests_changed.recv() => {}
            }
        }
    })
    .await
    .context("source blocked goal did not settle")?
}

pub async fn verify(
    access: &ConfigAccess,
    agent: &str,
    root: &Path,
    node: &str,
    session: &str,
    author: &str,
    observation: Value,
) -> Result<Value> {
    let query = format!(
        r#"{{ AgentRequest(filter: {{node_did: {{_eq: "{}"}}, session_id: {{_eq: "{}"}}, purpose: {{_eq: "normal"}}}}) {{ {} }} Goal(filter: {{node_did: {{_eq: "{}"}}, session_id: {{_eq: "{}"}}}}) {{ {} }} }}"#,
        gents_store::graphql::escape_graphql_string(node),
        gents_store::graphql::escape_graphql_string(session),
        gents::SIGNED_REQUEST_FIELDS,
        gents_store::graphql::escape_graphql_string(node),
        gents_store::graphql::escape_graphql_string(session),
        gents_protocol::goal::GOAL_FIELDS,
    );
    let mut goals_changed = access.subscribe_changes("Goal").await;
    let mut requests_changed = access.subscribe_changes("AgentRequest").await;
    let value = nuclei::time::timeout(Duration::from_secs(30), async {
        loop {
            let value = access.execute(&query).await?;
            let settled = value["data"]["Goal"]
                .as_array()
                .is_some_and(|rows| rows.len() == 1 && rows[0]["wrapup_completed"] == true)
                && value["data"]["AgentRequest"]
                    .as_array()
                    .is_some_and(|rows| {
                        rows.iter().all(|row| {
                            matches!(
                                row["lifecycle_state"].as_str(),
                                Some("completed" | "failed")
                            )
                        })
                    });
            if settled {
                return Ok::<_, anyhow::Error>(value);
            }
            nuclei::select! {
                _ = goals_changed.recv() => {}
                _ = requests_changed.recv() => {}
            }
        }
    })
    .await
    .context("budget wrap-up did not settle through the native owner")??;
    let ui: Value =
        serde_json::from_slice(&std::fs::read(root.join("editor-goal-recovery-ui.json"))?)?;
    ensure!(
        ui["sessionId"] == session,
        "goal recovery evidence crossed sessions"
    );
    ensure!(
        ui["sourceBlockedReasonObserved"] == true,
        "the editor did not acknowledge the source audit reason"
    );
    let rows: Vec<AgentRequestRow> = serde_json::from_value(value["data"]["AgentRequest"].clone())?;
    ensure!(
        rows.iter().all(|row| {
            !row.content
                .as_deref()
                .is_some_and(|content| content.contains(DRAFT))
                && row.input.as_ref().is_none_or(|input| {
                    input
                        .captured_context
                        .iter()
                        .all(|capture| capture.content != CAPTURED)
                })
        }),
        "goal resume submitted the composer draft or pending capture"
    );
    let goal = value["data"]["Goal"].as_array().context("goal rows")?;
    ensure!(goal.len() == 1, "goal recovery replaced the canonical goal");
    let goal = &goal[0];
    ensure!(
        goal["status"] == "budget_limited"
            && goal["token_budget"] == 1
            && goal["wrapup_requested"] == true
            && goal["wrapup_completed"] == true,
        "budget recovery did not retain its terminal native outcome: {goal}"
    );
    ensure!(
        observation["goal"]["goalId"] == goal["goal_id"],
        "goal observation crossed its native scope"
    );
    let mut failed = 0;
    let mut wrapups = 0;
    for row in &rows {
        gents_store::identity::request_receipt::verify_request_receipt_signature(row)?;
        ensure!(
            row.requester_did.as_deref() == Some(author),
            "goal recovery changed its requester"
        );
        if let Some(facts) = row
            .input
            .as_ref()
            .and_then(|input| input.goal_continuation.as_ref())
        {
            ensure!(
                row.agent_did.as_deref() == Some(agent)
                    && row.runtime_issuer_did.as_deref() == Some(agent)
                    && row.admission_signer_did.as_deref() == Some(agent),
                "continuation bypassed native signing"
            );
            ensure!(
                row.caused_by_trigger_id.as_deref() == goal["goal_id"].as_str(),
                "continuation belongs to a different goal"
            );
            let parent = rows
                .iter()
                .find(|parent| parent.doc_id == row.caused_by_parent_request_doc_id)
                .context("physical continuation predecessor")?;
            ensure!(
                parent.request_id != row.request_id,
                "goal continuation points to itself"
            );
            wrapups += usize::from(facts.wrapup);
        } else {
            ensure!(
                row.admission_signer_did.as_deref() == Some(author),
                "initial goal request lost its client signature"
            );
        }
        if row.lifecycle_state == Some(RequestLifecycleState::Failed) {
            failed += 1;
        } else {
            ensure!(
                row.lifecycle_state == Some(RequestLifecycleState::Completed),
                "goal work still running"
            );
        }
    }
    ensure!(
        failed == 1 && wrapups == 1,
        "usage failure or bounded budget wrap-up missing"
    );
    Ok(
        json!({"nodeDid":node,"sessionId":session,"goalId":goal["goal_id"],"verifiedSignatures":rows.len(),"sourceBlocked":serde_json::from_slice::<Value>(&std::fs::read(root.join("editor-goal-blocked-source.json"))?)?,"usageLimited":true,"budgetWrapupCompleted":true,"observation":observation,"ui":ui}),
    )
}

fn is_goal_input(request: &Value) -> bool {
    request["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["role"] == "user")
        .any(|message| match &message["content"] {
            Value::String(text) => text == "Return the fixture response.",
            Value::Array(parts) => parts
                .iter()
                .any(|part| part["text"] == "Return the fixture response."),
            _ => false,
        })
}
