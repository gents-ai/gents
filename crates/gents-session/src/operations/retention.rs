//! Lists which finished sessions of a node retention could delete.

use std::collections::BTreeMap;

use gents_protocol::background_completion::owes_completion_delivery;
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::operations::session::{
    KeepReason, RetentionPlan, RetentionPlanInput, RetentionPlanRow, SessionOperationError,
};
use gents_protocol::owed_delivery::{OwedSettlement, OwedSubject};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::session::SessionProvenance;
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::ASK_TOOL_NAME;
use gents_store::config_client::{ConfigAccess, ConfigApplyTxn, ConfigClientError};
use gents_store::graphql::escape_graphql_string;
use rapidhash::{RapidHashMap, RapidHashSet};
use serde_json::Value;

use crate::session::question::QuestionStatus;
use crate::session::retention::{retention_plan, Facts, SessionFacts};

struct Observed {
    sessions: Vec<Value>,
    live_request: RapidHashSet<String>,
    open_work: RapidHashSet<String>,
    unknown_open_work: RapidHashSet<String>,
    active_goal: RapidHashSet<String>,
    named_by: Option<RapidHashSet<String>>,
    templated_agents: RapidHashSet<String>,
    any_agent_templated: bool,
}

struct Named {
    named_by: Option<RapidHashSet<String>>,
    templated_agents: RapidHashSet<String>,
    any_agent_templated: bool,
}

pub(crate) struct Decided {
    pub(crate) doc_id: String,
    activity: Option<u64>,
    pub(crate) row: RetentionPlanRow,
}

pub(crate) async fn decide_in_txn(
    txn: &ConfigApplyTxn<'_>,
    input: &RetentionPlanInput,
) -> Result<Option<Vec<Decided>>, ConfigClientError> {
    let Some(observed) = observe(txn, input.node_did.as_str()).await? else {
        return Ok(None);
    };
    let mut facts = Vec::with_capacity(observed.sessions.len());
    let mut rows = Vec::with_capacity(observed.sessions.len());
    for row in &observed.sessions {
        let Some(session_id) = text(row, "session_id") else {
            continue;
        };
        let Some(doc_id) = text(row, "_docID") else {
            continue;
        };
        let last_activity_at = last_activity_at(row).map(str::to_owned);
        let activity = last_activity_at.as_deref().and_then(unix_seconds);
        facts.push(session_facts(
            row,
            &observed,
            input,
            session_id.clone(),
            activity,
        ));
        rows.push((
            doc_id,
            activity,
            RetentionPlanRow {
                session_id,
                agent_did: text(row, "agent_did"),
                title: row.pointer("/title/text").and_then(owned),
                last_activity_at,
                delete: false,
                reason: None,
            },
        ));
    }
    let decisions = retention_plan(&facts);
    let mut decided = Vec::with_capacity(rows.len());
    for ((doc_id, activity, mut row), (_, decision)) in rows.into_iter().zip(decisions) {
        row.delete = decision.delete;
        row.reason = decision.reason;
        decided.push(Decided {
            doc_id,
            activity,
            row,
        });
    }
    Ok(Some(decided))
}

pub async fn plan(
    access: &ConfigAccess,
    input: &RetentionPlanInput,
) -> Result<RetentionPlan, SessionOperationError> {
    if input.node_did.trim().is_empty() {
        return Err(SessionOperationError::FieldRequired("node_did"));
    }
    let node_did = input.node_did.as_str();
    let mut rows = access
        .transact_readonly("session.retention_plan", |txn| {
            Box::pin(decide_in_txn(txn, input))
        })
        .await
        .map_err(SessionOperationError::passthrough_error)?
        .ok_or_else(|| SessionOperationError::NodeAdministratorRequired {
            node_did: node_did.to_owned(),
        })?;
    rows.sort_by(|left, right| {
        match (left.activity, right.activity) {
            (Some(left), Some(right)) => left.cmp(&right),
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => std::cmp::Ordering::Equal,
        }
        .then_with(|| left.row.session_id.cmp(&right.row.session_id))
    });
    let would_delete = rows.iter().filter(|decided| decided.row.delete).count();
    let mut kept: BTreeMap<KeepReason, usize> = BTreeMap::new();
    for reason in rows.iter().filter_map(|decided| decided.row.reason) {
        *kept.entry(reason).or_default() += 1;
    }
    let sessions = rows
        .into_iter()
        .map(|decided| decided.row)
        .filter(|row| row.delete || input.include_kept)
        .collect();
    Ok(RetentionPlan {
        would_delete,
        kept,
        sessions,
    })
}

/// Closes the named sessions that are still finished, in the transaction that
/// decided it, and returns those it closed or found closed.
pub async fn close_finished(
    access: &ConfigAccess,
    input: &RetentionPlanInput,
    session_ids: &[String],
) -> Result<Vec<String>, SessionOperationError> {
    access
        .transact_signed_conflict_rebuild("session.close_finished", |txn| {
            Box::pin(async move {
                let Some(decided) = decide_in_txn(txn, input).await? else {
                    return Ok::<_, anyhow::Error>(None);
                };
                let mut closed = Vec::new();
                for session in decided {
                    if session.row.delete && session_ids.contains(&session.row.session_id) {
                        crate::session::interrupt_marker::close_in_txn(txn, &session.doc_id)
                            .await?;
                        closed.push(session.row.session_id);
                    }
                }
                Ok(Some(closed))
            })
        })
        .await
        .map_err(SessionOperationError::passthrough)?
        .ok_or_else(|| SessionOperationError::NodeAdministratorRequired {
            node_did: input.node_did.clone(),
        })
}

/// Opens sessions again that were closed for a removal that kept them.
pub async fn reopen(
    access: &ConfigAccess,
    node_did: &str,
    session_ids: &[String],
) -> Result<(), SessionOperationError> {
    if session_ids.is_empty() {
        return Ok(());
    }
    access
        .transact_signed_conflict_rebuild("session.reopen", |txn| {
            Box::pin(async move {
                for session_id in session_ids {
                    let doc_id = crate::request::interrupt::session_doc_id_in_txn(
                        txn, node_did, session_id, None,
                    )
                    .await?;
                    if let Some(doc_id) = doc_id {
                        crate::session::interrupt_marker::reopen_in_txn(txn, &doc_id).await?;
                    }
                }
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .map_err(SessionOperationError::passthrough)
}

async fn observe(
    txn: &ConfigApplyTxn<'_>,
    node_did: &str,
) -> Result<Option<Observed>, ConfigClientError> {
    if !txn.caller_holds_node_update(node_did).await? {
        return Ok(None);
    }
    let node = format!(
        r#"node_did: {{ _eq: "{}" }}"#,
        escape_graphql_string(node_did)
    );
    let Named {
        named_by,
        templated_agents,
        any_agent_templated,
    } = named(txn, &node).await?;
    Ok(Some(Observed {
        sessions: txn
            .cursor_rows(
                "AgentSession",
                "_docID session_id agent_did title observation started_by_node_did started_by_session_id provenance node_did",
                &node,
            )
            .await?,
        live_request: live_requests(txn, &node).await?,
        open_work: open_work(txn, &node).await?,
        unknown_open_work: unknown_open_work(txn, &node).await?,
        active_goal: active_goals(txn, &node).await?,
        named_by,
        templated_agents,
        any_agent_templated,
    }))
}

async fn live_requests(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let filter = unfinished(
        node,
        "lifecycle_state",
        &format!(
            "lifecycle_state: {{ _nin: {} }}",
            RequestLifecycleState::terminal_graphql_list()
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
    let mut open = open_calls(txn, node).await?;
    let controls = unfinished(node, "state", r#"state: { _nin: ["done", "denied"] }"#);
    let controls = txn
        .cursor_rows("AgentToolControl", "_docID session_id", &controls)
        .await?;
    open.extend(session_ids(&controls));
    open.extend(open_questions(txn, node).await?);
    Ok(open)
}

async fn open_calls(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let filter = format!(
        r#"{node}, _or: [{{ lifecycle_state: {{ _nin: {} }} }}, {{ lifecycle_state: {{ _eq: null }} }}, {{ status: {{ _like: "completionPending%" }} }}]"#,
        ToolCallState::terminal_graphql_list()
    );
    let rows = txn
        .cursor_rows(
            "AgentToolCall",
            "_docID session_id lifecycle_state status",
            &filter,
        )
        .await?;
    Ok(rows
        .iter()
        .filter(|row| call_open(row))
        .filter_map(|row| text(row, "session_id"))
        .collect())
}

fn call_open(row: &Value) -> bool {
    let Some(state) =
        text(row, "lifecycle_state").and_then(|value| ToolCallState::from_persisted(&value))
    else {
        return true;
    };
    !state.is_terminal() || owes_completion_delivery(state, text(row, "status").as_deref())
}

async fn open_questions(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let terminal: Vec<String> = QuestionStatus::ALL
        .into_iter()
        .filter(|status| status.is_terminal())
        .map(|status| format!("\"{}\"", status.as_str()))
        .collect();
    let filter = unfinished(
        node,
        "status",
        &format!("status: {{ _nin: [{}] }}", terminal.join(", ")),
    );
    let rows = txn
        .cursor_rows("Question", "_docID session_id", &filter)
        .await?;
    Ok(session_ids(&rows))
}

/// A Question is hidden from every caller but the person asked, so a hidden one leaves open work unknown.
async fn unknown_open_work(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashSet<String>, ConfigClientError> {
    let calls = finished_ask_calls(txn, node).await?;
    if calls.is_empty() {
        return Ok(RapidHashSet::default());
    }
    let mut visible = visible_questions(txn, node).await?;
    let mut by_request: RapidHashMap<String, Vec<String>> = RapidHashMap::default();
    let mut unknown: RapidHashSet<String> = RapidHashSet::default();
    for (session_id, request_id) in calls {
        match request_id {
            Some(request_id) => by_request.entry(request_id).or_default().push(session_id),
            None => {
                unknown.insert(session_id);
            }
        }
    }
    for (request_id, sessions) in by_request {
        let seen = visible.remove(&request_id).unwrap_or(0);
        if sessions.len() > seen {
            unknown.extend(sessions);
        }
    }
    Ok(unknown)
}

async fn finished_ask_calls(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<Vec<(String, Option<String>)>, ConfigClientError> {
    let filter = format!(
        r#"{node}, tool_name: {{ _eq: "{}" }}, lifecycle_state: {{ _eq: "{}" }}"#,
        escape_graphql_string(ASK_TOOL_NAME),
        ToolCallState::Completed.as_str()
    );
    let rows = txn
        .cursor_rows("AgentToolCall", "_docID session_id request_id", &filter)
        .await?;
    Ok(rows
        .iter()
        .filter_map(|row| Some((text(row, "session_id")?, text(row, "request_id"))))
        .collect())
}

async fn visible_questions(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<RapidHashMap<String, usize>, ConfigClientError> {
    let rows = txn
        .cursor_rows("Question", "_docID request_id", node)
        .await?;
    let mut counts: RapidHashMap<String, usize> = RapidHashMap::default();
    for request_id in rows.iter().filter_map(|row| text(row, "request_id")) {
        *counts.entry(request_id).or_default() += 1;
    }
    Ok(counts)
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
    let named_by = pending_owed_sessions(txn, node).await?.map(|owed| {
        named_by.extend(owed);
        named_by
    });
    Ok(Named {
        named_by,
        templated_agents,
        any_agent_templated,
    })
}

/// `None` when any pending delivery cannot be bound to a session.
async fn pending_owed_sessions(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
) -> Result<Option<RapidHashSet<String>>, ConfigClientError> {
    let owed = unfinished(
        node,
        "settlement",
        &format!(
            r#"settlement: {{ _nin: ["{}", "{}"] }}"#,
            OwedSettlement::Delivered.as_str(),
            OwedSettlement::Dropped.as_str()
        ),
    );
    let owed = txn
        .cursor_rows(
            "OwedDelivery",
            "_docID subject_kind subject_id subject_doc_id",
            &owed,
        )
        .await?;
    let mut sessions = RapidHashSet::default();
    let mut request_docs = Vec::new();
    for row in &owed {
        let (Some(kind), Some(subject)) = (text(row, "subject_kind"), text(row, "subject_id"))
        else {
            return Ok(None);
        };
        if kind == OwedSubject::Session.as_str() {
            sessions.insert(subject);
        } else if kind == OwedSubject::Request.as_str() {
            let Some(doc_id) = text(row, "subject_doc_id") else {
                return Ok(None);
            };
            request_docs.push(doc_id);
        } else {
            return Ok(None);
        }
    }
    let Some(by_request) = request_sessions(txn, node, &request_docs).await? else {
        return Ok(None);
    };
    sessions.extend(by_request);
    Ok(Some(sessions))
}

async fn request_sessions(
    txn: &ConfigApplyTxn<'_>,
    node: &str,
    request_docs: &[String],
) -> Result<Option<RapidHashSet<String>>, ConfigClientError> {
    if request_docs.is_empty() {
        return Ok(Some(RapidHashSet::default()));
    }
    let ids: Vec<String> = request_docs
        .iter()
        .map(|id| format!("\"{}\"", escape_graphql_string(id)))
        .collect();
    let filter = format!("{node}, _docID: {{ _in: [{}] }}", ids.join(", "));
    let rows = txn
        .cursor_rows("AgentRequest", "_docID session_id", &filter)
        .await?;
    let by_doc: RapidHashMap<String, Option<String>> = rows
        .iter()
        .filter_map(|row| text(row, "_docID").map(|doc| (doc, text(row, "session_id"))))
        .collect();
    let mut sessions = RapidHashSet::default();
    for doc_id in request_docs {
        let Some(session_id) = by_doc.get(doc_id).and_then(Option::as_ref) else {
            return Ok(None);
        };
        sessions.insert(session_id.clone());
    }
    Ok(Some(sessions))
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
    session_id: String,
    last_activity: Option<u64>,
) -> SessionFacts {
    let starter_is_local =
        text(row, "started_by_node_did").is_none_or(|starter| starter == input.node_did);
    SessionFacts {
        started_by: text(row, "started_by_session_id")
            .filter(|_| starter_is_local)
            .or_else(|| fork_source(row)),
        facts: Facts {
            limit: Some(input.older_than_secs),
            live_request: Some(observed.live_request.contains(&session_id)),
            open_work: open_work_fact(&session_id, observed),
            active_goal: Some(observed.active_goal.contains(&session_id)),
            named_by: named_by(&session_id, row, observed),
            kept_parent: None,
            last_activity,
            now: input.now,
        },
        session_id,
    }
}

fn fork_source(row: &Value) -> Option<String> {
    let provenance =
        serde_json::from_value::<SessionProvenance>(row.get("provenance")?.clone()).ok()?;
    provenance.fork.map(|fork| fork.source_session_id)
}

fn open_work_fact(session_id: &str, observed: &Observed) -> Option<bool> {
    if observed.open_work.contains(session_id) {
        return Some(true);
    }
    if observed.unknown_open_work.contains(session_id) {
        return None;
    }
    Some(false)
}

fn named_by(session_id: &str, row: &Value, observed: &Observed) -> Option<bool> {
    let named = observed.named_by.as_ref()?;
    if named.contains(session_id) {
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
