//! Lists which finished sessions of a node retention could delete.

use gents_protocol::goal_status::GoalStatus;
use gents_protocol::operations::session::{
    RetentionPlan, RetentionPlanInput, RetentionPlanRow, SessionOperationError,
};
use gents_protocol::owed_delivery::{OwedSettlement, OwedSubject};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::ToolCallState;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::Value;

use crate::session::retention::{retention_plan, Facts, SessionFacts};

struct Observed {
    sessions: Vec<Value>,
    live_request: RapidHashSet<String>,
    open_work: RapidHashSet<String>,
    active_goal: RapidHashSet<String>,
    named_by: RapidHashSet<String>,
    templated_agents: RapidHashSet<String>,
    any_agent_templated: bool,
}

struct Named {
    named_by: RapidHashSet<String>,
    templated_agents: RapidHashSet<String>,
    any_agent_templated: bool,
}

pub async fn plan(
    access: &ConfigAccess,
    input: &RetentionPlanInput,
) -> Result<RetentionPlan, SessionOperationError> {
    let node_did = input.node_did.as_str();
    let observed = access
        .transact_readonly("session.retention_plan", |txn| {
            Box::pin(observe(txn, node_did))
        })
        .await
        .map_err(|error: ConfigClientError| SessionOperationError::passthrough_error(error))?;

    let facts: Vec<SessionFacts> = observed
        .sessions
        .iter()
        .filter_map(|row| session_facts(row, &observed, input))
        .collect();
    let decisions = retention_plan(&facts);
    let sessions = observed
        .sessions
        .iter()
        .filter(|row| text(row, "session_id").is_some())
        .zip(decisions)
        .map(|(row, (session_id, decision))| RetentionPlanRow {
            session_id,
            agent_did: text(row, "agent_did"),
            title: row.pointer("/title/text").and_then(owned),
            last_activity_at: last_activity_at(row).map(str::to_owned),
            delete: decision.delete,
            reason: decision.reason,
        })
        .collect();
    Ok(RetentionPlan { sessions })
}

async fn observe(txn: &ConfigApplyTxn<'_>, node_did: &str) -> Result<Observed, ConfigClientError> {
    let node = format!(
        r#"node_did: {{ _eq: "{}" }}"#,
        escape_graphql_string(node_did)
    );
    let Named {
        named_by,
        templated_agents,
        any_agent_templated,
    } = named(txn, &node).await?;
    Ok(Observed {
        sessions: txn
            .cursor_rows(
                "AgentSession",
                "_docID session_id agent_did title observation started_by_node_did started_by_session_id node_did",
                &node,
            )
            .await?,
        live_request: live_requests(txn, &node).await?,
        open_work: open_work(txn, &node).await?,
        active_goal: active_goals(txn, &node).await?,
        named_by,
        templated_agents,
        any_agent_templated,
    })
}

async fn live_requests(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let filter = unfinished(
        node,
        "lifecycle_state",
        &format!(
            "lifecycle_state: {{ _in: {} }}",
            RequestLifecycleState::nonterminal_graphql_list()
        ),
    );
    let rows = txn
        .cursor_rows("AgentRequest", "_docID session_id", &filter)
        .await?;
    Ok(session_ids(&rows))
}

async fn open_work(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let calls = unfinished(
        node,
        "lifecycle_state",
        &format!(
            "lifecycle_state: {{ _in: {} }}",
            ToolCallState::nonterminal_graphql_list()
        ),
    );
    let calls = txn
        .cursor_rows("AgentToolCall", "_docID session_id", &calls)
        .await?;
    let controls = unfinished(node, "state", r#"state: { _nin: ["done", "denied"] }"#);
    let controls = txn
        .cursor_rows("AgentToolControl", "_docID session_id", &controls)
        .await?;
    let mut open = session_ids(&calls);
    open.extend(session_ids(&controls));
    Ok(open)
}

/// A paused or blocked goal can be resumed, so only a finished one lets go.
async fn active_goals(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let filter = unfinished(
        node,
        "status",
        &format!(
            r#"status: {{ _nin: ["{}", "{}"] }}"#,
            GoalStatus::Complete.as_str(),
            GoalStatus::Stopped.as_str()
        ),
    );
    let rows = txn
        .cursor_rows("Goal", "_docID session_id", &filter)
        .await?;
    Ok(session_ids(&rows))
}

async fn named(txn: &ConfigApplyTxn<'_>, node: &str) -> Result<Named, ConfigClientError> {
    let triggers = txn
        .cursor_rows("Trigger", "_docID session_id_template task_id", node)
        .await?;
    let mut named_by: RapidHashSet<String> = triggers
        .iter()
        .filter_map(|row| text(row, "session_id_template"))
        .filter(|value| literal_template(value))
        .collect();
    let (templated_agents, any_agent_templated) = templated_targets(txn, node, &triggers).await?;
    named_by.extend(pending_owed_sessions(txn, node).await?);
    Ok(Named {
        named_by,
        templated_agents,
        any_agent_templated,
    })
}

async fn pending_owed_sessions(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let owed = unfinished(
        node,
        "settlement",
        &format!(
            r#"settlement: {{ _eq: "{}" }}"#,
            OwedSettlement::Pending.as_str()
        ),
    );
    let owed = txn
        .cursor_rows("OwedDelivery", "_docID subject_kind subject_id", &owed)
        .await?;
    let subjects = |kind: OwedSubject| {
        owed.iter()
            .filter(move |row| text(row, "subject_kind").as_deref() == Some(kind.as_str()))
            .filter_map(|row| text(row, "subject_id"))
    };
    let mut sessions: RapidHashSet<String> = subjects(OwedSubject::Session).collect();
    let requests: Vec<String> = subjects(OwedSubject::Request)
        .map(|id| format!("\"{}\"", escape_graphql_string(&id)))
        .collect();
    if !requests.is_empty() {
        let filter = format!("{node}, request_id: {{ _in: [{}] }}", requests.join(", "));
        let rows = txn
            .cursor_rows("AgentRequest", "_docID session_id", &filter)
            .await?;
        sessions.extend(session_ids(&rows));
    }
    Ok(sessions)
}

fn literal_template(value: &str) -> bool {
    value == value.trim() && gents_documents::template::is_literal_template(value)
}

fn templated_trigger(row: &Value) -> bool {
    text(row, "session_id_template").is_some_and(|value| !literal_template(&value))
}

async fn templated_targets(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
    triggers: &[Value],
) -> Result<(RapidHashSet<String>, bool), ConfigClientError> {
    let mut agents: RapidHashSet<String> = RapidHashSet::default();
    let templated: Vec<&Value> = triggers
        .iter()
        .filter(|row| templated_trigger(row))
        .collect();
    if templated.is_empty() {
        return Ok((agents, false));
    }
    let tasks = txn
        .cursor_rows("Task", "_docID task_id agent_did", node)
        .await?;
    let by_task: RapidHashMap<String, Vec<Option<String>>> =
        tasks
            .iter()
            .fold(RapidHashMap::default(), |mut by_task, row| {
                if let Some(task_id) = text(row, "task_id") {
                    by_task
                        .entry(task_id)
                        .or_default()
                        .push(text(row, "agent_did"));
                }
                by_task
            });
    let mut unknown = false;
    for row in templated {
        let Some(task_agents) = text(row, "task_id").and_then(|task_id| by_task.get(&task_id))
        else {
            unknown = true;
            continue;
        };
        if task_agents.iter().any(Option::is_none) {
            unknown = true;
            continue;
        }
        agents.extend(task_agents.iter().flatten().cloned());
    }
    Ok((agents, unknown))
}

fn unfinished(node: &str, field: &str, condition: &str) -> String {
    format!("{node}, _or: [{{ {condition} }}, {{ {field}: {{ _eq: null }} }}]")
}

fn session_facts(
    row: &Value,
    observed: &Observed,
    input: &RetentionPlanInput,
) -> Option<SessionFacts> {
    let session_id = text(row, "session_id")?;
    let starter_is_local =
        text(row, "started_by_node_did").is_none_or(|starter| starter == input.node_did);
    Some(SessionFacts {
        started_by: text(row, "started_by_session_id").filter(|_| starter_is_local),
        facts: Facts {
            limit: Some(input.older_than_secs),
            live_request: Some(observed.live_request.contains(&session_id)),
            open_work: Some(observed.open_work.contains(&session_id)),
            active_goal: Some(observed.active_goal.contains(&session_id)),
            named_by: named_by(&session_id, row, observed),
            kept_parent: None,
            last_activity: last_activity_at(row).and_then(unix_seconds),
            now: input.now,
        },
        session_id,
    })
}

fn named_by(session_id: &str, row: &Value, observed: &Observed) -> Option<bool> {
    if observed.named_by.contains(session_id) {
        return Some(true);
    }
    let has_templated = observed.any_agent_templated || !observed.templated_agents.is_empty();
    if !has_templated {
        return Some(false);
    }
    // A templated Trigger renders to any session of its Task's agent, so whether it names this session is unknown.
    let session_agent = text(row, "agent_did");
    if observed.any_agent_templated
        || session_agent.is_none_or(|agent_did| observed.templated_agents.contains(&agent_did))
    {
        None
    } else {
        Some(false)
    }
}

fn last_activity_at(row: &Value) -> Option<&str> {
    row.pointer("/observation/last_activity_at")
        .and_then(Value::as_str)
}

fn unix_seconds(timestamp: &str) -> Option<u64> {
    let parsed = chrono::DateTime::parse_from_rfc3339(timestamp).ok()?;
    u64::try_from(parsed.timestamp()).ok()
}

fn session_ids(rows: &[Value]) -> RapidHashSet<String> {
    rows.iter()
        .filter_map(|row| text(row, "session_id"))
        .collect()
}

fn text(row: &Value, field: &str) -> Option<String> {
    row.get(field).and_then(owned)
}

fn owned(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

#[cfg(test)]
mod tests;
