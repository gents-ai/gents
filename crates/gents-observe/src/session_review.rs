//! What a session's agents changed, for a person to keep or undo afterwards.

use std::collections::BTreeMap;

use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use gents_protocol::document_query::{fields, get, rows, session_scope, Query, Selection};
use gents_protocol::file_inventory::{FileChangeMetadata, FileImageMetadata};
use gents_protocol::session::SessionScope;
use gents_protocol::session_review::{ReviewedCommand, ReviewedEdit, ReviewedFile, SessionReview};
use gents_protocol::tool_call::ToolCallState;
use gents_protocol::tool_names::{BASH_TOOL_NAME, EDIT_FILE_TOOL_NAME, WRITE_FILE_TOOL_NAME};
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
    let mut unreadable_edits = 0;
    for (scope, agent_did) in scopes {
        let (calls, unsettled) = load_calls(access, &scope).await?;
        working |= unsettled;
        let changes = load_changes(access, &scope, &calls).await?;
        unreadable_edits += calls
            .iter()
            .filter(|(doc_id, call)| {
                call.kind == CallKind::Edit && !changes.contains_key(doc_id.as_str())
            })
            .count();
        for (tool_call_doc_id, change) in changes.into_iter().flat_map(|(doc_id, recorded)| {
            recorded.into_iter().map(move |one| (doc_id.clone(), one))
        }) {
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
        commands.extend(
            calls
                .into_iter()
                .filter(|(_, call)| call.kind == CallKind::Command)
                .map(|(tool_call_doc_id, call)| ReviewedCommand {
                    tool_call_doc_id,
                    session_id: scope.session_id.clone(),
                    request_id: call.request_id,
                    agent_did: agent_did.clone(),
                    ran_at: call.ended_at,
                }),
        );
    }
    commands.sort_by(|left, right| {
        (left.ran_at, &left.tool_call_doc_id).cmp(&(right.ran_at, &right.tool_call_doc_id))
    });
    Ok(SessionReview {
        node_did: node_did.to_owned(),
        session_id: session_id.to_owned(),
        working,
        sessions_elsewhere,
        unreadable_edits: unreadable_edits.try_into().unwrap_or(u32::MAX),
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
    kind: CallKind,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallKind {
    Command,
    /// A file edit that completed, so it recorded the versions on both sides.
    Edit,
    Other,
}

/// The scope's settled tool calls, and whether any call has not settled, such
/// as a command still running in the background after its turn ended.
async fn load_calls(
    access: &ConfigAccess,
    scope: &SessionScope,
) -> Result<(BTreeMap<String, Call>, bool)> {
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
    let mut unsettled = false;
    for row in rows(&response, "AgentToolCall") {
        let state = get(row, call::LIFECYCLE_STATE).and_then(ToolCallState::from_persisted);
        match state {
            Some(state) if state.is_terminal() => {}
            Some(_) => {
                unsettled = true;
                continue;
            }
            None => continue,
        }
        let (Some(doc_id), Some(request_id), Some(ended_at)) = (
            row["_docID"].as_str(),
            get(row, call::REQUEST_ID),
            row["completed_at"].as_str(),
        ) else {
            continue;
        };
        calls.insert(
            doc_id.to_owned(),
            Call {
                request_id: request_id.to_owned(),
                ended_at: DateTime::parse_from_rfc3339(ended_at)
                    .context("a settled tool call has an invalid completion time")?
                    .with_timezone(&Utc),
                kind: match get(row, call::TOOL_NAME) {
                    Some(BASH_TOOL_NAME) => CallKind::Command,
                    Some(EDIT_FILE_TOOL_NAME | WRITE_FILE_TOOL_NAME)
                        if state == Some(ToolCallState::Completed) =>
                    {
                        CallKind::Edit
                    }
                    _ => CallKind::Other,
                },
            },
        );
    }
    Ok((calls, unsettled))
}

/// What the scope's Agent recorded for `calls`.
async fn load_changes(
    access: &ConfigAccess,
    scope: &SessionScope,
    calls: &BTreeMap<String, Call>,
) -> Result<BTreeMap<String, Vec<FileChangeMetadata>>> {
    use fields::tool_file_inventory as inventory;
    let query = Query::select(
        Selection::doc_id()
            .field(inventory::TOOL_CALL_DOC_ID)
            .field(inventory::CHANGES),
    )
    .filter(session_scope(
        &scope.node_did,
        &scope.session_id,
        scope.requester_did.as_deref(),
    ))
    .render();
    let response = access
        .transact_readonly("session_review.changes", |txn| {
            let query = &query;
            Box::pin(async move {
                let mut response = txn.run(query).await?;
                if let Some(rows) = response["data"]["ToolFileInventory"].as_array_mut() {
                    rows.retain(|row| {
                        row["tool_call_doc_id"]
                            .as_str()
                            .is_some_and(|call| calls.contains_key(call))
                    });
                }
                gents_session::file_contents::retain_captured_rows_in_txn(
                    txn,
                    scope,
                    &mut response,
                    "ToolFileInventory",
                )
                .await?;
                Ok::<_, anyhow::Error>(response)
            })
        })
        .await?;
    let mut changes = BTreeMap::<String, Vec<FileChangeMetadata>>::new();
    for row in rows(&response, "ToolFileInventory") {
        let Some(tool_call_doc_id) = get(row, inventory::TOOL_CALL_DOC_ID) else {
            continue;
        };
        let recorded: Option<Vec<FileChangeMetadata>> =
            serde_json::from_value(row["changes"].clone())
                .context("a recorded file change is malformed")?;
        changes
            .entry(tool_call_doc_id.to_owned())
            .or_default()
            .extend(recorded.unwrap_or_default());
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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    #[nuclei::test]
    async fn a_command_still_running_after_its_turn_keeps_the_agent_working() {
        let node = Arc::new(
            gents_store::test_support::node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(node.as_ref())
            .await
            .unwrap();
        let call = |key: &str, state: &str, completed: &str| {
            format!(
                r#"create_AgentToolCall(input: {{
                    node_did: "did:test:agent", tool_call_key: "session-1:{key}",
                    request_id: "request-1", session_id: "session-1", message_sequence: 1,
                    tool_name: "bash", tool_call_id: "{key}", status: "called",
                    lifecycle_state: "{state}", await_mode: "background",
                    started_at: "2026-07-29T00:00:00Z"{completed}
                }}) {{ _docID }}"#
            )
        };
        let response = node
            .execute(
                &gents_store::test_support::filed_rows(
                    &node,
                    &format!(
                        "mutation {{ done: {} running: {} }}",
                        call(
                            "done",
                            "completed",
                            r#", completed_at: "2026-07-29T00:00:01Z""#
                        ),
                        call("running", "running", ""),
                    ),
                )
                .await,
            )
            .await;
        assert!(!response.has_errors(), "{:?}", response.errors);
        let access = ConfigAccess::local_as(
            node.clone(),
            node.node_identity_did().unwrap().parse().unwrap(),
        );
        let scope = SessionScope {
            node_did: "did:test:agent".into(),
            session_id: "session-1".into(),
            requester_did: None,
        };
        let (calls, unsettled) = load_calls(&access, &scope).await.unwrap();
        assert!(unsettled);
        assert_eq!(calls.len(), 1);
    }
}
