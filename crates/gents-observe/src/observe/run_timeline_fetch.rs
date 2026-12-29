use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde_json::Value;

use crate::observe::run_timeline::{
    build::build_run_timeline,
    events::RunTimeline,
    rows::{
        RunTimelineRows, TimelineCompactionRow, TimelineGoalVersionRow, TimelineInferenceCallRow,
        TimelineMessageRow, TimelineProviderContextReductionRow, TimelineRenderedRequestRef,
        TimelineRenderedRequestRow, TimelineRequestRow, TimelineSessionRow, TimelineToolCallRow,
    },
};
#[cfg(any(test, feature = "test-fixtures"))]
use crate::observe::run_timeline_fetch::event_loaders::{
    load_timeline_tool_observations_for_session, resolve_timeline_messages_for_session,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_session_tool_calls(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<TimelineToolCallRow>> {
    let observations =
        load_timeline_tool_observations_for_session(access, node_did, session_id, requester_did)
            .await?;
    let messages =
        resolve_timeline_messages_for_session(access, node_did, session_id, requester_did).await?;
    event_loaders::resolve_timeline_tool_observations(
        access,
        node_did,
        session_id,
        requester_did,
        observations,
        &messages,
    )
    .await
}

pub async fn load_accepted_tool_calls(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    tool_doc_ids: &[String],
) -> Result<Vec<TimelineToolCallRow>> {
    let observations = event_loaders::load_timeline_tool_observations(
        access,
        node_did,
        session_id,
        requester_did,
        tool_doc_ids,
    )
    .await?;
    let sequences = observations
        .iter()
        .filter(|observation| !observation.is_derived())
        .filter_map(|observation| observation.row.message_sequence)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let messages = event_loaders::resolve_timeline_messages_at_sequences(
        access,
        node_did,
        session_id,
        requester_did,
        &sequences,
    )
    .await?;
    let mut sequences_seen = BTreeSet::new();
    for message in &messages {
        sequences_seen.insert(message.sequence);
    }
    let message_index = event_loaders::MessageIndex::new(&messages);
    let mut calls = Vec::with_capacity(observations.len());
    for observation in observations {
        let call = if observation.is_derived() {
            event_loaders::resolve_derived_accepted_tool(
                access,
                node_did,
                session_id,
                requester_did,
                observation,
            )
            .await?
        } else {
            let sequence = observation
                .row
                .message_sequence
                .context("accepted tool lacks its accepted message sequence")?;
            anyhow::ensure!(
                sequences_seen.contains(&sequence),
                "accepted tool sequence has no canonical messages"
            );
            event_loaders::resolve_tool_payloads_indexed(observation, &message_index)?
        };
        anyhow::ensure!(
            call.session_id == session_id,
            "accepted tool call crossed the requested session scope"
        );
        calls.push(call);
    }
    Ok(calls)
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_accepted_tool_arguments(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    tool_doc_id: &str,
) -> Result<Vec<String>> {
    let tool_doc_id = tool_doc_id.to_owned();
    Ok(
        load_accepted_tool_calls(access, node_did, session_id, requester_did, &[tool_doc_id])
            .await?
            .into_iter()
            .map(|call| call.args)
            .collect(),
    )
}

pub async fn load_run_timeline(access: &ConfigAccess, request_id: &str) -> Result<RunTimeline> {
    let mut timeline = build_run_timeline(load_run_timeline_rows(access, request_id).await?);
    if let Some(node_did) = timeline.node_did.as_deref() {
        let diagnostics = match timeline.session_id.as_deref() {
            Some(session_id) => {
                gents_session::background_diagnostics::load_background_completion_diagnostics_for_session(
                    access, node_did, session_id,
                )
                .await
            }
            None => gents_session::background_diagnostics::load_background_completion_diagnostics(access, node_did).await,
        };
        match diagnostics {
            Ok(diagnostics) => {
                timeline.background_completions = diagnostics
                    .epochs
                    .into_iter()
                    .filter(|epoch| {
                        timeline
                            .session_id
                            .as_deref()
                            .is_some_and(|session_id| epoch.session_id == session_id)
                            || epoch.root_request_id == timeline.request_id
                            || epoch.active_request_id == timeline.request_id
                    })
                    .collect();
            }
            Err(error) => {
                timeline.background_completion_diagnostics_error = Some(error.to_string());
            }
        }
        if let Err(error) = name_serving_accounts(access, node_did, &mut timeline.events).await {
            tracing::debug!(%error, "timeline call accounts unavailable");
        }
    }
    Ok(timeline)
}

async fn name_serving_accounts(
    access: &ConfigAccess,
    node_did: &str,
    events: &mut [crate::observe::run_timeline::events::RunTimelineEvent],
) -> Result<()> {
    let accounts = gents_inference::auth::credential::list_accounts(access, node_did).await?;
    let backends = access
        .transact_readonly("timeline.serving_accounts", |txn| {
            Box::pin(
                async move { gents_documents::list_inference_backends_in_txn(txn, node_did).await },
            )
        })
        .await?;
    for event in events {
        let crate::observe::run_timeline::events::RunTimelineEvent::InferenceCall(call) = event
        else {
            continue;
        };
        let Some(backend) = backends
            .iter()
            .find(|backend| call.backend_id.as_deref() == Some(backend.backend_id.as_str()))
        else {
            continue;
        };
        let Some(at) = call
            .started_at
            .as_deref()
            .or(call.queued_at.as_deref())
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
        else {
            continue;
        };
        let since = gents_inference::auth::credential::backend_account(backend, &accounts)
            .flatten()
            .and_then(|account| account.connected_at);
        if since.is_none_or(|since| at >= since) {
            call.account =
                Some(gents_inference::auth::credential::serving_account(backend, &accounts).label);
        }
    }
    Ok(())
}

/// How long [`load_settled_run_timeline_rows`] waits out a run's incomplete
/// canonical output before failing.
pub const RUN_TIMELINE_SETTLE_BOUND: std::time::Duration = std::time::Duration::from_secs(10);
const RUN_TIMELINE_SETTLE_RETRY: std::time::Duration = std::time::Duration::from_millis(50);

/// Whether `error` is a canonical read that is incomplete rather than
/// failed, as the canonical output owner classifies it: recoverable once its
/// immutable dependencies arrive.
fn reconstruction_incomplete(error: &anyhow::Error) -> bool {
    gents_session::session::canonical_read_loading(error)
}

/// [`load_run_timeline_rows`] for a run read just after it ran: a header
/// published before its segments' relationships (or an unresolved closing
/// segment still replicating) is incomplete, not failed, so the read waits
/// that window out for at most `bound`. Any other error, and incompleteness
/// that outlives `bound`, fails.
pub async fn load_settled_run_timeline_rows(
    access: &ConfigAccess,
    request_id: &str,
    bound: std::time::Duration,
) -> Result<RunTimelineRows> {
    load_settled_run_timeline_rows_in_session(access, request_id, None, bound).await
}

/// [`load_settled_run_timeline_rows`] of the request document `request_doc_id`.
pub async fn load_settled_run_timeline_rows_of_document(
    access: &ConfigAccess,
    request_doc_id: &str,
    bound: std::time::Duration,
) -> Result<RunTimelineRows> {
    settled_rows(access, RootRequest::Document(request_doc_id), bound).await
}

/// [`load_settled_run_timeline_rows`] of the request `request_id` names in the
/// session `session_id`, or in whichever session holds the only one.
pub async fn load_settled_run_timeline_rows_in_session(
    access: &ConfigAccess,
    request_id: &str,
    session_id: Option<&str>,
    bound: std::time::Duration,
) -> Result<RunTimelineRows> {
    let root = match session_id {
        Some(session_id) => RootRequest::IdInSession(request_id, session_id),
        None => RootRequest::Id(request_id),
    };
    settled_rows(access, root, bound).await
}

async fn settled_rows(
    access: &ConfigAccess,
    root: RootRequest<'_>,
    bound: std::time::Duration,
) -> Result<RunTimelineRows> {
    let deadline = nuclei::time::Instant::now() + bound;
    loop {
        match root_timeline_rows(access, root).await {
            Err(error)
                if reconstruction_incomplete(&error) && nuclei::time::Instant::now() < deadline =>
            {
                nuclei::time::sleep(RUN_TIMELINE_SETTLE_RETRY).await;
            }
            result => return result,
        }
    }
}

pub async fn load_run_timeline_rows(
    access: &ConfigAccess,
    request_id: &str,
) -> Result<RunTimelineRows> {
    root_timeline_rows(access, RootRequest::Id(request_id)).await
}

async fn root_timeline_rows(
    access: &ConfigAccess,
    root: RootRequest<'_>,
) -> Result<RunTimelineRows> {
    let request = load_timeline_root_request(access, root).await?;
    let root_session_id = request.session_id.clone();

    let mut requests = match root_session_id.as_deref() {
        Some(session_id) => {
            load_timeline_requests_for_session(
                access,
                request
                    .node_did
                    .as_deref()
                    .context("timeline root request has no session owner")?,
                session_id,
                request.requester_did.as_deref(),
            )
            .await?
        }
        None => Vec::new(),
    };
    ensure_unique_timeline_request_ids(&requests)?;
    merge_timeline_request(&mut requests, request.clone())?;
    let request_doc_id = request
        .doc_id
        .as_deref()
        .context("timeline root AgentRequest has no _docID")?;
    for child in load_timeline_child_requests(access, request_doc_id).await? {
        if child.caused_by_parent_request_doc_id.as_deref() != Some(request_doc_id) {
            continue;
        }
        /* A child's cause is its author's text: one that does not fit this
        timeline is left out of it. */
        if child.caused_by_parent_request_id.as_deref() != Some(request.request_id.as_str())
            || requests
                .iter()
                .any(|held| held.request_id == child.request_id && held.doc_id != child.doc_id)
        {
            tracing::warn!(
                request_doc_id,
                child_doc_id = ?child.doc_id,
                "leaving out a caused request that does not fit its cause"
            );
            continue;
        }
        merge_timeline_request(&mut requests, child)?;
    }

    let rendered_request_refs = match (request.node_did.as_deref(), request.session_id.as_deref()) {
        (Some(node_did), Some(session_id)) => {
            load_timeline_rendered_request_refs(access, node_did, session_id, request_doc_id)
                .await?
        }
        _ => Vec::new(),
    };

    let mut session_scopes = BTreeSet::new();
    for request in &requests {
        if let Some(session_id) = request.session_id.as_deref() {
            let owner = request
                .node_did
                .as_deref()
                .filter(|owner| !owner.trim().is_empty())
                .context("timeline session request has no owner")?;
            session_scopes.insert((
                owner.to_owned(),
                session_id.to_owned(),
                request.requester_did.clone(),
            ));
        }
    }

    let request_doc_ids = timeline_request_doc_ids(&requests)?;
    let mut messages = Vec::new();
    let mut tool_calls = Vec::new();
    let mut compactions = Vec::new();
    let mut rendered_requests = Vec::new();
    for (owner, session_id, requester) in &session_scopes {
        let scope_request_doc_ids = requests
            .iter()
            .filter(|row| {
                row.node_did.as_deref() == Some(owner.as_str())
                    && row.session_id.as_deref() == Some(session_id.as_str())
                    && row.requester_did == *requester
            })
            .filter_map(|row| row.doc_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let include_unbound = root_session_id.as_deref() == Some(session_id.as_str());
        let observations = load_timeline_tool_observations_for_requests(
            access,
            owner,
            session_id,
            requester.as_deref(),
            &scope_request_doc_ids,
        )
        .await?;
        let session_messages = resolve_timeline_messages_for_requests(
            access,
            owner,
            session_id,
            requester.as_deref(),
            &scope_request_doc_ids,
            include_unbound,
        )
        .await?;
        tool_calls.extend(
            event_loaders::resolve_timeline_tool_observations(
                access,
                owner,
                session_id,
                requester.as_deref(),
                observations,
                &session_messages,
            )
            .await?,
        );
        messages.extend(session_messages);
        compactions.extend(
            load_timeline_compactions_for_requests(
                access,
                owner,
                session_id,
                requester.as_deref(),
                &scope_request_doc_ids,
            )
            .await?,
        );
        rendered_requests.extend(
            load_timeline_rendered_requests_for_requests(
                access,
                owner,
                session_id,
                requester.as_deref(),
                &scope_request_doc_ids,
            )
            .await?,
        );
    }
    let goal_versions = match root_session_id.as_deref() {
        Some(session_id) => {
            load_timeline_goal_versions_for_session(
                access,
                request
                    .node_did
                    .as_deref()
                    .context("timeline root request has no goal owner")?,
                session_id,
            )
            .await?
        }
        None => Vec::new(),
    };
    let mut inference_calls =
        load_timeline_inference_calls_for_requests(access, &request_doc_ids).await?;
    let mut provider_context_reductions =
        load_timeline_provider_context_reductions_for_requests(access, &request_doc_ids).await?;

    let request_bindings = timeline_request_bindings(&requests, &request)?;
    messages.retain(|row| {
        request_scoped_row_is_in_timeline(&request_bindings, None, row.request_doc_id.as_deref())
    });
    tool_calls.retain(|row| {
        request_scoped_row_is_in_timeline(
            &request_bindings,
            row.request_id.as_deref(),
            row.request_doc_id.as_deref(),
        )
    });
    inference_calls.retain(|row| {
        request_scoped_row_is_in_timeline(
            &request_bindings,
            Some(row.request_id.as_str()),
            row.request_doc_id.as_deref(),
        )
    });
    compactions.retain(|row| {
        request_scoped_row_is_in_timeline(
            &request_bindings,
            row.request_id.as_deref(),
            row.request_doc_id.as_deref(),
        )
    });
    provider_context_reductions.retain(|row| {
        request_scoped_row_is_in_timeline(
            &request_bindings,
            Some(row.request_id.as_str()),
            Some(row.request_doc_id.as_str()),
        )
    });
    rendered_requests.retain(|row| {
        request_scoped_row_is_in_timeline(
            &request_bindings,
            row.request_id.as_deref(),
            row.request_doc_id.as_deref(),
        )
    });
    validate_request_scoped_rows(
        &request_bindings,
        &messages,
        &tool_calls,
        &inference_calls,
        &compactions,
        &provider_context_reductions,
        &rendered_requests,
    )?;
    validate_child_tool_bridges(&request, &requests, &tool_calls)?;
    // `child_request_id` is the single-request projection of a session-message
    // call. A job row's many caused requests come from
    // `session_origin::requests_caused_by_calls`.
    let caused = gents_session::session::origin::caused_requests(
        access,
        tool_calls.iter().filter_map(|row| row.doc_id.as_deref()),
    )
    .await?;
    for row in &mut tool_calls {
        row.child_request_id = row
            .doc_id
            .as_deref()
            .and_then(|doc_id| caused.get(doc_id))
            .cloned();
    }

    let session = match root_session_id.as_deref() {
        Some(session_id) => {
            let owner = request
                .node_did
                .as_deref()
                .filter(|owner| !owner.trim().is_empty())
                .context("timeline root request has no session owner")?;
            load_timeline_session(access, owner, session_id, request.requester_did.as_deref())
                .await?
        }
        None => None,
    };

    Ok(RunTimelineRows {
        request,
        session,
        requests,
        messages,
        tool_calls,
        goal_versions,
        inference_calls,
        compactions,
        provider_context_reductions,
        rendered_requests,
        rendered_request_refs,
    })
}

mod context_loaders;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod event_loaders;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod event_loaders;
mod goal_history;
mod query_helpers;
mod request_loaders;
#[cfg(test)]
mod request_tests;
#[cfg(test)]
mod tool_payload_tests;
#[cfg(any(test, feature = "test-fixtures"))]
pub mod validation;
#[cfg(not(any(test, feature = "test-fixtures")))]
mod validation;

use context_loaders::load_timeline_session;
pub use event_loaders::load_timeline_inference_calls_for_requests;
use event_loaders::{
    load_timeline_compactions_for_requests, load_timeline_provider_context_reductions_for_requests,
    load_timeline_rendered_request_refs, load_timeline_rendered_requests_for_requests,
    load_timeline_tool_observations_for_requests, resolve_timeline_messages_for_requests,
};
use goal_history::load_timeline_goal_versions_for_session;
use query_helpers::load_rows;
pub use request_loaders::load_timeline_request_by_id;
use request_loaders::{
    load_timeline_child_requests, load_timeline_requests_for_session, load_timeline_root_request,
    RootRequest,
};
use validation::{
    ensure_unique_timeline_request_ids, merge_timeline_request, request_scoped_row_is_in_timeline,
    timeline_request_bindings, timeline_request_doc_ids, validate_child_tool_bridges,
    validate_request_scoped_rows,
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_incomplete_reconstruction_is_waited_out() {
        use gents_protocol::output::ReconstructionError;
        let wrapped = |error: ReconstructionError| {
            anyhow::Error::new(error)
                .context("resolving canonical AgentMessage header for timeline")
                .context("timeline.canonical_session_messages")
        };
        assert!(reconstruction_incomplete(&wrapped(
            ReconstructionError::UnresolvedClose {
                close_doc_id: "close".into()
            }
        )));
        assert!(reconstruction_incomplete(&wrapped(
            ReconstructionError::MissingSegment {
                close_doc_id: "close".into(),
                ordinal: 1
            }
        )));
        assert!(!reconstruction_incomplete(&wrapped(
            ReconstructionError::AccessDenied {
                doc_id: "denied".into()
            }
        )));
        assert!(!reconstruction_incomplete(&anyhow::anyhow!(
            "unresolved closing segment"
        )));
    }
}
