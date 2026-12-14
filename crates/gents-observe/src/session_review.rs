//! What a session's agents changed, for a person to keep or undo afterwards.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::document_query::{fields, get, rows, session_scope, Query, Selection};
use gents_protocol::file_inventory::{FileChangeMetadata, FileImageMetadata};
use gents_protocol::session::SessionScope;
use gents_protocol::session_review::{ReviewedCommand, ReviewedEdit, ReviewedFile, SessionReview};
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::BASH_TOOL_NAME;
use gents_session::session::caused::load_caused_sessions_as;
use gents_session::session::load_latest_request;
use gents_store::client_error::{BridgeError, BridgeErrorCode};
use gents_store::config_client::ConfigAccess;

pub mod undo;

/// The recorded edits of `session_id` and of every session it started on the
/// same runtime, grouped by file and oldest first.
pub async fn load_session_review(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
) -> Result<SessionReview> {
    let session = access
        .transact_readonly("session_review.scope", |txn| {
            Box::pin(
                gents_store::config_client::agent_session::load_agent_session_owner_in_txn(
                    txn, node_did, session_id,
                ),
            )
        })
        .await?
        .context(BridgeError::new(
            BridgeErrorCode::ProjectionPending,
            "This chat's changes are not available yet. Open them again after it syncs.",
        ))?;
    let root = SessionScope {
        node_did: node_did.to_owned(),
        session_id: session_id.to_owned(),
        requester_did: session.session.requester_did.clone(),
    };
    let latest = load_latest_request(
        access,
        node_did,
        session_id,
        Some(root.requester_did.as_deref()),
    )
    .await?;
    let mut working = latest.is_some_and(|request| !request.observed.lifecycle_state.is_terminal());
    let mut scopes = vec![(root.clone(), session.session.agent_did.clone())];
    let mut sessions_elsewhere = 0;
    for started in load_caused_sessions_as(access, std::slice::from_ref(&root)).await? {
        working |= started
            .latest
            .lifecycle_state
            .is_none_or(|state| !state.is_terminal());
        if started.scope.node_did == node_did {
            scopes.push((started.scope, started.agent_did));
        } else {
            sessions_elsewhere += 1;
        }
    }
    let mut files = BTreeMap::<String, Vec<ReviewedEdit>>::new();
    let mut commands = Vec::new();
    for (scope, agent_did) in scopes {
        let calls = load_calls(access, &scope).await?;
        for (tool_call_doc_id, change) in load_changes(access, &scope).await? {
            let Some(call) = calls.get(&tool_call_doc_id) else {
                continue;
            };
            if change.before == change.after
                && !matches!(change.before, FileImageMetadata::Unavailable { .. })
            {
                continue;
            }
            files
                .entry(absolute(&change))
                .or_default()
                .push(ReviewedEdit {
                    tool_call_doc_id,
                    session_id: scope.session_id.clone(),
                    request_id: call.request_id.clone(),
                    agent_did: agent_did.clone(),
                    edited_at: call.ended_at,
                    change,
                });
        }
        commands.extend(calls.into_iter().filter(|(_, call)| call.command).map(
            |(tool_call_doc_id, call)| ReviewedCommand {
                tool_call_doc_id,
                session_id: scope.session_id.clone(),
                request_id: call.request_id,
                agent_did: agent_did.clone(),
                ran_at: call.ended_at,
            },
        ));
    }
    commands.sort_by(|left, right| {
        (left.ran_at, &left.tool_call_doc_id).cmp(&(right.ran_at, &right.tool_call_doc_id))
    });
    Ok(SessionReview {
        node_did: node_did.to_owned(),
        session_id: session_id.to_owned(),
        working,
        sessions_elsewhere,
        files: files
            .into_iter()
            .map(|(path, edits)| ReviewedFile {
                path,
                edits: oldest_first(edits),
            })
            .collect(),
        commands,
    })
}

struct Call {
    request_id: String,
    ended_at: DateTime<Utc>,
    command: bool,
}

async fn load_calls(access: &ConfigAccess, scope: &SessionScope) -> Result<BTreeMap<String, Call>> {
    use fields::agent_tool_call as call;
    let response = access
        .read(
            &Query::select(
                Selection::doc_id()
                    .field(call::REQUEST_ID)
                    .field(call::TOOL_NAME)
                    .field(call::LIFECYCLE_STATE)
                    .field(call::COMPLETED_AT),
            )
            .filter(session_scope(
                &scope.node_did,
                &scope.session_id,
                scope.requester_did.as_deref(),
            ))
            .render(),
        )
        .await?;
    let mut calls = BTreeMap::new();
    for row in rows(&response, "AgentToolCall") {
        let settled = get(row, call::LIFECYCLE_STATE)
            .and_then(ToolCallState::from_persisted)
            .is_some_and(ToolCallState::is_terminal);
        let (Some(doc_id), Some(request_id), Some(ended_at)) = (
            row["_docID"].as_str(),
            get(row, call::REQUEST_ID),
            row["completed_at"].as_str(),
        ) else {
            continue;
        };
        if !settled {
            continue;
        }
        calls.insert(
            doc_id.to_owned(),
            Call {
                request_id: request_id.to_owned(),
                ended_at: DateTime::parse_from_rfc3339(ended_at)
                    .context("a settled tool call has an invalid completion time")?
                    .with_timezone(&Utc),
                command: get(row, call::TOOL_NAME) == Some(BASH_TOOL_NAME),
            },
        );
    }
    Ok(calls)
}

async fn load_changes(
    access: &ConfigAccess,
    scope: &SessionScope,
) -> Result<Vec<(String, FileChangeMetadata)>> {
    use fields::tool_file_inventory as inventory;
    let response = access
        .read(
            &Query::select(
                Selection::doc_id()
                    .field(inventory::TOOL_CALL_DOC_ID)
                    .field(inventory::CHANGES),
            )
            .filter(session_scope(
                &scope.node_did,
                &scope.session_id,
                scope.requester_did.as_deref(),
            ))
            .render(),
        )
        .await?;
    let mut changes = Vec::new();
    for row in rows(&response, "ToolFileInventory") {
        let Some(tool_call_doc_id) = get(row, inventory::TOOL_CALL_DOC_ID) else {
            continue;
        };
        if row["changes"].is_null() {
            continue;
        }
        let recorded: Vec<FileChangeMetadata> = serde_json::from_value(row["changes"].clone())
            .context("a recorded file change is malformed")?;
        changes.extend(
            recorded
                .into_iter()
                .map(|change| (tool_call_doc_id.to_owned(), change)),
        );
    }
    Ok(changes)
}

fn absolute(change: &FileChangeMetadata) -> String {
    std::path::Path::new(&change.root)
        .join(&change.path)
        .to_string_lossy()
        .into_owned()
}

/// Completion order. Edits that settled in one transaction share a time, so
/// among those the one that begins where the last ended comes next.
fn oldest_first(mut edits: Vec<ReviewedEdit>) -> Vec<ReviewedEdit> {
    edits.sort_by(|left, right| {
        (left.edited_at, &left.tool_call_doc_id).cmp(&(right.edited_at, &right.tool_call_doc_id))
    });
    let mut ordered = Vec::<ReviewedEdit>::with_capacity(edits.len());
    while let Some(first) = edits.first() {
        let together = edits
            .iter()
            .take_while(|edit| edit.edited_at == first.edited_at)
            .count();
        let follows = |candidate: &ReviewedEdit| match ordered.last() {
            Some(last) => last.change.after == candidate.change.before,
            None => !edits[..together]
                .iter()
                .any(|other| other.change.after == candidate.change.before),
        };
        let next = edits[..together].iter().position(follows).unwrap_or(0);
        ordered.push(edits.remove(next));
    }
    ordered
}
