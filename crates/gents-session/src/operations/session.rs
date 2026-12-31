#[cfg(feature = "embedded-node")]
use std::sync::Arc;

#[cfg(feature = "embedded-node")]
use defra_node::Node as EmbeddedNode;
use gents_protocol::operations::session::{
    OutstandingBackgroundWork, SessionArchiveInput, SessionEntry, SessionForkBoundary,
    SessionForkCopied, SessionForkInput, SessionForkReceipt, SessionHistoryInput,
    SessionHistoryPage, SessionListInput, SessionOperationError, SessionRef, SessionRenameInput,
    SessionRenameReceipt, SessionState,
};
#[cfg(feature = "embedded-node")]
use gents_protocol::operations::session::{SessionResumeReceipt, SessionStopReceipt};
use gents_protocol::session::{AgentSession, SessionArchiveReceipt, SessionScope};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::NodeIdentity;
use rapidhash::{HashMapExt, RapidHashMap};

use crate::session::{
    fork_edit_on, fork_on, rename_session_on, set_session_archived_on, ForkBoundary, ForkError,
    ForkParams, HistorySelection,
};
#[cfg(feature = "embedded-node")]
use crate::session::{
    resume_session_with_access, stop_session_with_access, SessionControlError,
    SessionExecutionWitness,
};
use crate::views::{FiledSessions, SessionRow};

fn required(field: &'static str, value: &str) -> Result<(), SessionOperationError> {
    if value.trim().is_empty() {
        return Err(SessionOperationError::FieldRequired(field));
    }
    Ok(())
}

fn require_ref(reference: &SessionRef) -> Result<(), SessionOperationError> {
    required("node_did", &reference.node_did)?;
    required("session_id", &reference.session_id)
}

async fn read_sessions(
    access: &ConfigAccess,
    input: &SessionListInput,
) -> Result<Vec<SessionRow>, SessionOperationError> {
    access
        .read_view(&crate::views::SessionList {
            input: input.clone(),
        })
        .await
        .map_err(SessionOperationError::passthrough_error)
}

async fn request_counts(
    access: &ConfigAccess,
    sessions: FiledSessions,
) -> Result<RapidHashMap<SessionScope, u64>, SessionOperationError> {
    let mut counts = RapidHashMap::new();
    if sessions.is_empty() {
        return Ok(counts);
    }
    for row in crate::views::load_request_scopes(access, &sessions)
        .await
        .map_err(SessionOperationError::passthrough_error)?
    {
        if let Some(scope) = sessions.session_of(&row) {
            *counts.entry(scope.clone()).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

pub async fn list(
    access: &ConfigAccess,
    input: &SessionListInput,
) -> Result<Vec<SessionEntry>, SessionOperationError> {
    let sessions = read_sessions(access, input).await?;
    let filed = FiledSessions::of(&sessions);
    let counts = request_counts(access, filed.clone()).await?;
    let turns = crate::views::turns::load_turn_reports(access, filed)
        .await
        .map_err(SessionOperationError::passthrough_error)?;
    let entries: Vec<SessionEntry> = sessions
        .into_iter()
        .map(|SessionRow { session, .. }| {
            let scope = SessionScope::from(&session);
            let turn_report = turns
                .get(&(scope.node_did.clone(), scope.session_id.clone()))
                .cloned()
                .unwrap_or_default();
            SessionEntry {
                request_count: counts.get(&scope).copied().unwrap_or_default(),
                state: SessionState::of(&session),
                turn_budget: turn_report.budget,
                turns_used: turn_report.used,
                end_reason: turn_report.end_reason,
                outstanding_background_work: Vec::new(),
                turn_targets: Vec::new(),
                steers: Vec::new(),
                session,
            }
        })
        .collect();
    Ok(entries)
}

fn exactly_one<T>(mut found: Vec<T>, reference: &SessionRef) -> Result<T, SessionOperationError> {
    match found.len() {
        0 => Err(SessionOperationError::NotFound {
            node_did: reference.node_did.clone(),
            session_id: reference.session_id.clone(),
        }),
        1 => Ok(found.remove(0)),
        _ => Err(SessionOperationError::Ambiguous {
            node_did: reference.node_did.clone(),
            session_id: reference.session_id.clone(),
        }),
    }
}

fn selector(reference: &SessionRef) -> SessionListInput {
    SessionListInput {
        node_did: Some(reference.node_did.clone()),
        requester_did: reference.requester_did.clone(),
        session_id: Some(reference.session_id.clone()),
        include_archived: true,
        since: None,
        limit: None,
    }
}

async fn resolve(
    access: &ConfigAccess,
    reference: &SessionRef,
) -> Result<AgentSession, SessionOperationError> {
    require_ref(reference)?;
    exactly_one(
        read_sessions(access, &selector(reference))
            .await?
            .into_iter()
            .map(|row| row.session)
            .collect(),
        reference,
    )
}

pub(crate) async fn session_doc_id(
    access: &ConfigAccess,
    reference: &SessionRef,
) -> Result<String, SessionOperationError> {
    let session = resolve(access, reference).await?;
    use gents_protocol::document_query::{
        fields::agent_session as fields, session_scope, Query, Selection,
    };
    let rendered = Query::<fields::Doc>::select(Selection::<fields::Doc>::doc_id())
        .filter(session_scope(
            &session.node_did,
            &session.session_id,
            session.requester_did.as_deref(),
        ))
        .limit(2)
        .render();
    let response = access
        .read(&rendered)
        .await
        .map_err(SessionOperationError::passthrough_error)?;
    let rows = response
        .pointer("/data/AgentSession")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut ids = rows
        .into_iter()
        .filter_map(|row| row["_docID"].as_str().map(str::to_owned))
        .collect::<Vec<_>>();
    match ids.len() {
        1 => Ok(ids.remove(0)),
        0 => Err(SessionOperationError::NotFound {
            node_did: reference.node_did.clone(),
            session_id: reference.session_id.clone(),
        }),
        _ => Err(SessionOperationError::Ambiguous {
            node_did: reference.node_did.clone(),
            session_id: reference.session_id.clone(),
        }),
    }
}

async fn load_outstanding_background_work(
    access: &ConfigAccess,
    session: &AgentSession,
) -> Result<Vec<OutstandingBackgroundWork>, SessionOperationError> {
    use gents_protocol::background_completion::CompletionDelivery;
    use gents_protocol::document_query::{
        fields::agent_request as request_fields, fields::agent_tool_call as fields, session_scope,
        Filter, Query, Selection,
    };

    let query = Query::select(
        Selection::doc_id()
            .field(fields::TOOL_CALL_ID)
            .field(fields::TOOL_NAME)
            .field(fields::REQUEST_ID)
            .field(fields::REQUEST_DOC_ID)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::STATUS)
            .field(fields::STARTED_AT)
            .field(fields::COMPLETED_AT),
    )
    .filter(session_scope(
        &session.node_did,
        &session.session_id,
        session.requester_did.as_deref(),
    ))
    .filter(Filter::eq(fields::AWAIT_MODE, "background"))
    .render();
    let response = access
        .read(&query)
        .await
        .map_err(SessionOperationError::passthrough_error)?;

    let mut candidates = Vec::new();
    let mut has_settled = false;
    for row in response
        .pointer("/data/AgentToolCall")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
    {
        let lifecycle_state = row["lifecycle_state"].as_str().unwrap_or_default();
        let status = row["status"].as_str().unwrap_or_default();
        let is_active = gents_protocol::tool_call::ToolCallState::from_persisted(lifecycle_state)
            .is_some_and(|state| !state.is_terminal());
        let delivery = CompletionDelivery::parse(status);
        let is_pending_delivery = matches!(delivery, Some(CompletionDelivery::Pending { .. }));
        let settlement_reason = match delivery {
            Some(CompletionDelivery::SettledWithoutWake { reason }) => Some(reason.to_owned()),
            _ => None,
        };
        if !is_active && !is_pending_delivery && settlement_reason.is_none() {
            continue;
        }
        let Some(tool_call_doc_id) = row["_docID"].as_str() else {
            continue;
        };
        if settlement_reason.is_some() {
            has_settled = true;
        }
        let parent_doc_id = row["request_doc_id"].as_str().map(str::to_owned);
        candidates.push((
            parent_doc_id,
            OutstandingBackgroundWork {
                tool_call_doc_id: tool_call_doc_id.to_owned(),
                tool_call_id: row["tool_call_id"].as_str().unwrap_or_default().to_owned(),
                tool_name: row["tool_name"].as_str().unwrap_or_default().to_owned(),
                request_id: row["request_id"].as_str().unwrap_or_default().to_owned(),
                lifecycle_state: lifecycle_state.to_owned(),
                status: status.to_owned(),
                settlement_reason,
                started_at: row["started_at"].as_str().map(str::to_owned),
                completed_at: row["completed_at"].as_str().map(str::to_owned),
            },
        ));
    }

    if !has_settled {
        return Ok(candidates.into_iter().map(|(_, item)| item).collect());
    }

    let settled_parent_doc_ids: Vec<&str> = candidates
        .iter()
        .filter(|(_, item)| item.settlement_reason.is_some())
        .filter_map(|(parent_doc_id, _)| parent_doc_id.as_deref())
        .collect();
    if settled_parent_doc_ids.is_empty() {
        return Ok(candidates.into_iter().map(|(_, item)| item).collect());
    }

    let parents_query = Query::select(
        Selection::doc_id()
            .field(request_fields::REQUEST_ID)
            .field(request_fields::CREATED_AT),
    )
    .filter(session_scope(
        &session.node_did,
        &session.session_id,
        session.requester_did.as_deref(),
    ))
    .filter(Filter::any_of(
        request_fields::DOC_ID,
        settled_parent_doc_ids,
    ));
    let interactive_query =
        crate::request::lifecycle::wake_eligibility::later_interactive_turns_query(
            &session.node_did,
            &session.session_id,
            session.requester_did.as_deref(),
            None,
        );
    let rendered = gents_protocol::document_query::QuerySet::new()
        .root("parents", &parents_query)
        .root("interactive", &interactive_query)
        .render();
    let req_response = access
        .read(&rendered)
        .await
        .map_err(SessionOperationError::passthrough_error)?;
    let parent_rows: Vec<gents_protocol::row::AgentRequestRow> =
        serde_json::from_value(req_response["data"]["parents"].clone())
            .map_err(SessionOperationError::passthrough_error)?;
    let interactive_rows: Vec<gents_protocol::row::AgentRequestRow> =
        serde_json::from_value(req_response["data"]["interactive"].clone())
            .map_err(SessionOperationError::passthrough_error)?;

    let parent_by_doc: RapidHashMap<&str, &gents_protocol::row::AgentRequestRow> = parent_rows
        .iter()
        .filter_map(|row| row.doc_id.as_deref().map(|doc_id| (doc_id, row)))
        .collect();

    let items = candidates
        .into_iter()
        .filter(|(parent_doc_id, item)| {
            if item.settlement_reason.is_none() {
                return true;
            }
            let Some(parent_doc_id) = parent_doc_id.as_deref() else {
                return true;
            };
            let Some(parent) = parent_by_doc.get(parent_doc_id) else {
                return true;
            };
            !crate::request::lifecycle::wake_eligibility::has_later_interactive_turn(
                &interactive_rows,
                parent_doc_id,
                parent.created_at.as_deref(),
                &parent.request_id,
            )
        })
        .map(|(_, item)| item)
        .collect();
    Ok(items)
}

pub async fn get(
    access: &ConfigAccess,
    reference: &SessionRef,
) -> Result<SessionEntry, SessionOperationError> {
    require_ref(reference)?;
    let mut entry = exactly_one(list(access, &selector(reference)).await?, reference)?;
    entry.outstanding_background_work =
        load_outstanding_background_work(access, &entry.session).await?;
    entry.turn_targets = gents_inference::served_target::load_session_turn_targets(
        access,
        &entry.session.node_did,
        &entry.session.session_id,
    )
    .await
    .map_err(SessionOperationError::passthrough_error)?;
    entry.steers =
        crate::views::steers::load_steer_receipts(access, &SessionScope::from(&entry.session))
            .await
            .map_err(SessionOperationError::passthrough_error)?;
    Ok(entry)
}

/// One page of the session's messages, native or imported.
pub async fn history(
    access: &ConfigAccess,
    input: &SessionHistoryInput,
) -> Result<SessionHistoryPage, SessionOperationError> {
    require_ref(&input.session)?;
    let selection = HistorySelection::of(input)?;
    let reference = &input.session;
    access
        .transact_readonly::<_, anyhow::Error, _>("session.history", |txn| {
            let (selection, reference) = (selection.clone(), reference.clone());
            Box::pin(async move {
                let found = txn
                    .read_view(&crate::views::SessionList {
                        input: selector(&reference),
                    })
                    .await?;
                let session = match exactly_one(found, &reference) {
                    Ok(SessionRow { session, .. }) => session,
                    Err(error) => return Ok(Err(error)),
                };
                Ok(Ok(selection
                    .read_in_txn(
                        txn,
                        &session.node_did,
                        session.requester_did.as_deref(),
                        &session.session_id,
                    )
                    .await?))
            })
        })
        .await
        .map_err(SessionOperationError::passthrough)?
}

pub async fn rename(
    access: &ConfigAccess,
    input: &SessionRenameInput,
) -> Result<SessionRenameReceipt, SessionOperationError> {
    let title = input.title.trim();
    required("title", title)?;
    let found = resolve(access, &input.session).await?;
    let requester =
        found
            .requester_did
            .as_deref()
            .ok_or_else(|| SessionOperationError::RequesterMissing {
                session_id: found.session_id.clone(),
            })?;
    rename_session_on(access, &found.node_did, requester, &found.session_id, title)
        .await
        .map_err(SessionOperationError::passthrough)?;
    Ok(SessionRenameReceipt {
        node_did: found.node_did,
        session_id: found.session_id,
        title: title.to_owned(),
    })
}

pub async fn set_archived(
    access: &ConfigAccess,
    actor: &dyn NodeIdentity,
    input: &SessionArchiveInput,
) -> Result<SessionArchiveReceipt, SessionOperationError> {
    let found = resolve(access, &input.session).await?;
    let expected_revision = input.expected_revision.unwrap_or(found.archive_revision);
    if i64::try_from(expected_revision).is_err() {
        return Err(SessionOperationError::RevisionOutOfRange {
            revision: expected_revision,
        });
    }
    set_session_archived_on(
        access,
        &found.node_did,
        &found.session_id,
        actor,
        expected_revision,
        input.archived,
    )
    .await
    .map_err(SessionOperationError::passthrough)
}

fn fork_failure(error: ForkError, found: &AgentSession) -> SessionOperationError {
    match error {
        ForkError::ForkSourceNotFound(_) => SessionOperationError::NotFound {
            node_did: found.node_did.clone(),
            session_id: found.session_id.clone(),
        },
        ForkError::ForkNotSameAgent => SessionOperationError::RequesterMismatch {
            session_id: found.session_id.clone(),
        },
        ForkError::ForkSourceBusy => SessionOperationError::ForkSourceBusy {
            session_id: found.session_id.clone(),
        },
        ForkError::ForkAtUserTurnOutOfRange(at_user_turn, user_messages) => {
            SessionOperationError::ForkTurnOutOfRange {
                session_id: found.session_id.clone(),
                at_user_turn,
                user_messages,
            }
        }
        ForkError::ForkMessageNotEditable(message_key) => {
            SessionOperationError::ForkMessageNotEditable {
                message_key,
                reason: "it is not a user message of this session".to_owned(),
            }
        }
        ForkError::ForkAgentNotFound(agent_did) => {
            SessionOperationError::AgentUnavailable { agent_did }
        }
        ForkError::CrossAgentForkUnavailable => SessionOperationError::CrossAgentForkUnavailable,
        ForkError::ForkRelationshipIncomplete {
            session_id, source, ..
        } => SessionOperationError::ForkRelationshipsIncomplete {
            session_id,
            source: source.into(),
        },
        ForkError::ForkRecoveryIntentRequired(session_id) => {
            SessionOperationError::ForkRecoveryIntentRequired { session_id }
        }
        ForkError::ForkCopyFailed(source) => SessionOperationError::passthrough(source),
        error @ ForkError::ForkFilesTooLarge(_) => SessionOperationError::passthrough_error(error),
    }
}

pub async fn fork(
    access: &ConfigAccess,
    input: &SessionForkInput,
) -> Result<SessionForkReceipt, SessionOperationError> {
    let found = resolve(access, &input.source).await?;
    let params = |boundary| ForkParams {
        source_session_id: &found.session_id,
        boundary,
        caller_node_did: &found.node_did,
        caller_requester_did: found.requester_did.as_deref(),
        target_agent_did: input.target_agent_did.as_deref(),
    };
    let (session_id, copied) = match &input.boundary {
        SessionForkBoundary::UserTurn(at_user_turn) => {
            let outcome = fork_on(access, params(ForkBoundary::UserTurn(*at_user_turn)))
                .await
                .map_err(|error| fork_failure(error, &found))?;
            (
                outcome.session_id,
                Some(SessionForkCopied {
                    messages: outcome.copied_messages,
                    tool_calls: outcome.copied_tool_calls,
                    tool_results: outcome.copied_tool_results,
                    compaction_entries: outcome.copied_compaction_entries,
                }),
            )
        }
        SessionForkBoundary::BeforeMessage {
            message_key,
            child_session_id,
            client_did,
        } => {
            required("message_key", message_key)?;
            if child_session_id.trim().is_empty() || child_session_id != child_session_id.trim() {
                return Err(SessionOperationError::ForkChildNotCanonical {
                    child_session_id: child_session_id.clone(),
                });
            }
            if client_did.trim().is_empty() || access.actor_did().as_deref() != Some(client_did) {
                return Err(SessionOperationError::ForkClientMismatch {
                    client_did: client_did.clone(),
                });
            }
            let child = fork_edit_on(
                access,
                params(ForkBoundary::BeforeMessageKey(message_key)),
                child_session_id,
                client_did,
            )
            .await
            .map_err(|error| fork_failure(error, &found))?;
            (child, None)
        }
    };
    Ok(SessionForkReceipt {
        node_did: found.node_did,
        source_session_id: found.session_id,
        session_id,
        copied,
    })
}

#[cfg(feature = "embedded-node")]
fn control_failure(error: SessionControlError, found: &AgentSession) -> SessionOperationError {
    match error {
        SessionControlError::IdentityRequired => SessionOperationError::IdentityRequired,
        SessionControlError::ActorUnavailable
        | SessionControlError::ManagedSignerRequired
        | SessionControlError::RuntimeActorAuthority(_) => SessionOperationError::IdentityRequired,
        SessionControlError::RemoteNode { node_did } => {
            SessionOperationError::RemoteNodeUnsupported { node_did }
        }
        SessionControlError::SessionNotFound { session_id } => SessionOperationError::NotFound {
            node_did: found.node_did.clone(),
            session_id,
        },
        SessionControlError::ResumeBlocked {
            session_id,
            blocker,
        } => SessionOperationError::ResumeBlocked {
            session_id,
            blocker,
        },
        SessionControlError::ProcessOwnershipUnverifiable { session_id, source } => {
            SessionOperationError::ProcessOwnershipUnverifiable {
                session_id,
                source: source.into(),
            }
        }
        SessionControlError::Access(source) => SessionOperationError::passthrough_error(source),
        SessionControlError::Failed(source) => SessionOperationError::passthrough(source),
    }
}

#[cfg(feature = "embedded-node")]
pub async fn stop(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    reference: &SessionRef,
) -> Result<SessionStopReceipt, SessionOperationError> {
    let found = resolve(access, reference).await?;
    stop_session_with_access(
        node,
        access,
        &found.node_did,
        &found.session_id,
        found.requester_did.as_deref(),
    )
    .await
    .map_err(|error| control_failure(error, &found))
}

#[cfg(feature = "embedded-node")]
pub async fn resume(
    node: &Arc<EmbeddedNode>,
    access: &ConfigAccess,
    reference: &SessionRef,
    executions: Arc<dyn SessionExecutionWitness>,
) -> Result<SessionResumeReceipt, SessionOperationError> {
    let found = resolve(access, reference).await?;
    resume_session_with_access(
        node,
        access,
        &found.node_did,
        &found.session_id,
        found.requester_did.as_deref(),
        executions,
    )
    .await
    .map_err(|error| control_failure(error, &found))?;
    Ok(SessionResumeReceipt {
        node_did: found.node_did,
        session_id: found.session_id,
    })
}
