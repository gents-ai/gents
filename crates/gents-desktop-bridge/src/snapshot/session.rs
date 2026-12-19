use rapidhash::{HashMapExt, HashSetExt, RapidHashMap, RapidHashSet};
use std::collections::BTreeMap;

use crate::client_runtime::ClientRuntime;
use chrono::{DateTime, Utc};
use gents_observe::client_projection::query::{
    CanonicalTranscriptDependencies, SessionTranscriptQueryPage,
};
use gents_observe::client_projection::store::ClientStore;
use gents_protocol::job::{JobOutcome, JobState};
use gents_protocol::message::Message;
use gents_protocol::output::rows::TranscriptMessageRow;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::row::{AgentRequestRow, AgentToolCallRow};
use gents_protocol::transcript::present_message;
use gents_store::config_client::{ConfigAccess, ConfigRead, TransactionFailure};

use super::super::cause_derivation::{derive_tool_call_cause, RequestEvidence, ToolCallEvidence};
use super::super::types::{
    is_live_turn_state, normalize_optional, turn_state_label, CommandDenialView,
    DerivedCancelCauseView, DesktopSessionSnapshot, MessageReconstructionView, MessageView,
    PendingTurnView, QuestionReplyView, ReconstructionState, RenderedTimelineItem,
    RequestOriginView, RequestOutcomeView, RetryEligibilityView, SessionCompactionView,
    SessionContextView, SessionLiveDeltaView, SessionLiveTextPatchView,
    SessionProjectionRevisionView, SessionTimelinePageView, ToolCallView,
};
use super::request_matches_node;
use super::timeline::{build_rendered_timeline, insert_turn_targets};

pub(super) fn question_reply_view(
    store: &ClientStore,
    question_store: &ClientStore,
    request: &AgentRequestRow,
) -> Option<QuestionReplyView> {
    let evidence = request
        .input
        .as_ref()
        .and_then(|input| input.question_reply.as_ref());
    let observed_question = store
        .mailbox_items
        .iter()
        .chain(&question_store.mailbox_items)
        .any(|item| {
            Some(item.doc_id.as_str()) == request.caused_by_source_doc_id.as_deref()
                && item.kind == "ask"
                && item.action == "start_request"
                && Some(item.target_node_did.as_str()) == request.node_did.as_deref()
                && item.session_id == request.session_id
                && Some(item.requester_did.as_str()) == request.requester_did.as_deref()
        });
    let source = gents_protocol::question_reply_source::question_reply_source(
        matches!(
            gents_session::request::lifecycle::request_origin(request),
            gents_session::request::lifecycle::RequestOrigin::Person
        ),
        request.caused_by_source_doc_id.as_deref(),
        evidence.map(|reply| reply.source_doc_id.as_str()),
        observed_question,
    )?;
    Some(QuestionReplyView {
        source_doc_id: source.to_owned(),
        answer: evidence.map(|reply| reply.answer.clone()),
    })
}

#[path = "session/command_denial.rs"]
mod command_denial;
#[path = "session/context_projection.rs"]
mod context_projection;
#[path = "session/goal_provenance.rs"]
pub(super) mod goal_provenance;
#[path = "session/inference_activity.rs"]
pub(crate) mod inference_activity;
#[path = "session/live_delta.rs"]
mod live_delta;
#[path = "session/pending_turn.rs"]
mod pending_turn;
#[path = "session/projection.rs"]
mod projection;
#[path = "session/request_context.rs"]
mod request_context;
#[path = "session/timeline_page.rs"]
mod timeline_page;

use command_denial::command_denial_from_row;
pub use context_projection::attach_last_request_context;
use context_projection::{build_session_context_from_stores, usize_to_i64};
#[cfg(test)]
use gents_observe::client_inference::decode_latest_request_context;
use gents_observe::client_inference::{
    decode_request_context_row, has_context_accounting, load_latest_session_request_context,
    LoadedRequestContext,
};
pub use live_delta::{build_session_live_delta, LiveDeltaBase};
#[cfg(test)]
pub(crate) use live_delta::{build_session_live_delta_from_store, LiveDeltaStores};
use pending_turn::{project_pending_turn, project_retry_eligibility};
#[cfg(test)]
pub(crate) use projection::render_transcript_rows;
pub(crate) use projection::render_transcript_rows_with_provenance;
use projection::{build_session_snapshot_from_store_for_node_with_transcript, SessionProjection};
pub use request_context::load_session_context_details;
use timeline_page::insert_timeline_item_by_sequence;
pub use timeline_page::{apply_session_timeline_page, apply_session_timeline_page_with_query};

pub(super) fn message_is_runtime_control(
    message: &gents_protocol::output::TranscriptMessage,
    input_request: Option<&AgentRequestRow>,
) -> bool {
    if gents_protocol::output::authored::is_output_obligation(
        message.role,
        message.request_doc_id.as_deref(),
        &message.message_key,
    ) {
        return true;
    }
    let request_input = input_request
        .and_then(|request| request.input.as_ref())
        .cloned()
        .unwrap_or_default();
    gents_session::request::lifecycle::is_runtime_control_message(
        &request_input,
        &message.message_key,
    )
}

pub(super) fn request_origin_view(request: &AgentRequestRow) -> Option<RequestOriginView> {
    use gents_session::request::lifecycle::RequestOrigin;
    Some(
        match gents_session::request::lifecycle::request_origin(request) {
            RequestOrigin::Person => return None,
            RequestOrigin::SessionMessage { .. } => {
                let source = request
                    .input
                    .as_ref()
                    .and_then(|input| input.started_by.as_ref());
                RequestOriginView::SessionMessage {
                    display_body:
                        gents_session::request::lifecycle::signed_session_message_display_body(
                            request,
                        )
                        .map(str::to_owned),
                    sender_node_did: source.map(|source| source.node_did.clone()),
                    sender_session_id: source.map(|source| source.session_id.clone()),
                    sender_request_id: normalize_optional(
                        request.caused_by_parent_request_id.as_deref(),
                    ),
                }
            }
            RequestOrigin::Trigger {
                trigger_id,
                trigger_kind,
            } => RequestOriginView::Trigger {
                display_body: gents_observe::triggers::engine::trigger_display_body(request)
                    .map(str::to_owned),
                trigger_id: trigger_id.to_owned(),
                trigger_kind: trigger_kind.map(str::to_owned),
            },
            RequestOrigin::GoalContinuation {
                goal_id,
                sequence,
                wrapup,
            } => RequestOriginView::GoalContinuation {
                retry: gents_observe::goal::goal_retry_presentation(request).map(|retry| {
                    crate::types::GoalRetryPresentationView {
                        cause: retry.cause,
                        attempt: retry.attempt,
                        max: retry.max,
                    }
                }),
                goal_id: goal_id.map(str::to_owned),
                sequence,
                wrapup,
            },
            RequestOrigin::BackgroundCompletion => RequestOriginView::BackgroundCompletion {
                notification: false,
                tool_call_id: None,
                reason: None,
                result_range: None,
                tool_call_doc_id: None,
                tool_name: None,
                status_kind: None,
            },
        },
    )
}

pub(super) fn message_origin(
    message: &gents_protocol::output::TranscriptMessage,
    input_request: Option<&AgentRequestRow>,
) -> Option<RequestOriginView> {
    use gents_session::request::lifecycle::presentation_origin::{
        classify, request_facts, Facts, Kind,
    };
    let mut facts = input_request.map(request_facts).unwrap_or(Facts {
        user_role: true,
        output_obligation: false,
        completion_notification: false,
        goal_continuation: false,
        completion_wake: false,
        parent_tool: false,
        trigger: false,
    });
    facts.user_role = message.role == gents_protocol::output::MessageRole::User;
    facts.output_obligation = gents_protocol::output::authored::is_output_obligation(
        message.role,
        message.request_doc_id.as_deref(),
        &message.message_key,
    );
    facts.completion_notification =
        gents_protocol::background_completion::is_background_completion_notification_message_key(
            &message.message_key,
        );
    let kind = classify(facts);
    if matches!(kind, Kind::OtherRole | Kind::RuntimeControl) {
        return None;
    }
    if kind == Kind::BackgroundResult {
        let tool_call_doc_id = match &message.publication {
            gents_protocol::output::MessagePublication::ToolDelivery { tool_call_doc_id } => {
                Some(tool_call_doc_id.clone())
            }
            _ => None,
        };
        let metadata = message.blocks.iter().find_map(|block| {
            let gents_protocol::output::MessageBlock::Text { text } = block else {
                return None;
            };
            let gents_protocol::output::PayloadPresentation::Composed { parts } =
                &text.presentation
            else {
                return None;
            };
            gents_protocol::rendering::completion_metadata(parts)
        });
        return Some(RequestOriginView::BackgroundCompletion {
            notification: true,
            tool_call_id: metadata.as_ref().map(|info| info.tool_call_id.clone()),
            reason: metadata.as_ref().and_then(|info| info.reason.clone()),
            result_range: metadata
                .as_ref()
                .map(|info| crate::types::CompletionResultRangeView {
                    start_byte: info.result_start_byte,
                    end_byte: info.result_end_byte,
                }),
            tool_call_doc_id,
            tool_name: metadata.as_ref().map(|info| info.tool_name.clone()),
            status_kind: metadata.as_ref().map(|info| info.status.clone()),
        });
    }
    input_request.and_then(request_origin_view)
}

pub(super) fn request_is_background_completion(request: &AgentRequestRow) -> bool {
    request
        .input
        .as_ref()
        .is_some_and(gents_session::request::lifecycle::is_background_completion_request)
}

pub(super) fn authored_prompt_message_key(request_doc_id: &str) -> String {
    format!("authored:{request_doc_id}:prompt")
}

/// A compaction made between two model calls of one request. The runtime
/// records it as a `ProviderContextReduction`, apart from the session's
/// `CompactionEntry` rows.
struct LoadedReduction {
    reduction_key: String,
    /// The last stored message the compaction covered.
    anchor_sequence: Option<i64>,
    summary: Option<String>,
    messages_compacted: Option<i64>,
    original_tokens: Option<i64>,
    compacted_tokens: Option<i64>,
    created_at: Option<String>,
}

#[cfg(test)]
pub fn build_session_snapshot_from_store(
    store: &gents_observe::client_projection::store::ClientStore,
    session_id: &str,
    preferred_request_id: Option<&str>,
) -> Option<DesktopSessionSnapshot> {
    build_session_snapshot_from_store_for_node(store, None, session_id, preferred_request_id)
}

#[cfg(test)]
pub fn build_session_snapshot_from_store_for_node(
    store: &gents_observe::client_projection::store::ClientStore,
    node_did: Option<&str>,
    session_id: &str,
    preferred_request_id: Option<&str>,
) -> Option<DesktopSessionSnapshot> {
    build_session_snapshot_from_store_for_node_with_transcript(
        SessionProjection {
            store,
            transcript_store: store,
            context_store: store,
            canonical_dependencies: None,
            prompt_ownership: None,
            request_projection: None,
            transcript_is_bounded: false,
            context_totals_exact: true,
            pending_owner_known: true,
            include_live_tail: true,
            turn_targets: &[],
        },
        node_did,
        session_id,
        preferred_request_id,
    )
}

#[cfg(test)]
pub async fn build_session_snapshot_for_node(
    core: &ClientRuntime,
    node_did: Option<&str>,
    session_id: &str,
    preferred_request_id: Option<&str>,
) -> Option<DesktopSessionSnapshot> {
    // The desktop holds no replica: it reads the routed runtime as the User.
    let access = node_did
        .map(|node_did| crate::snapshot::node_reads(core, node_did))
        .transpose()
        .expect("routed runtime reads")
        .unwrap_or_else(|| {
            ConfigAccess::Graphql(gents_store::config_client::GraphqlEndpoint::anonymous(
                "http://127.0.0.1:1/api/v0/graphql",
            ))
        });
    build_session_snapshot_for_node_with_transcript(
        core,
        &access,
        node_did,
        session_id,
        preferred_request_id,
        SessionReadInputs {
            transcript_store: None,
            canonical_dependencies: None,
            context_store: None,
            prompt_ownership: None,
            context_totals_exact: true,
            include_live_tail: true,
            request_projection: None,
            turn_targets: &[],
        },
    )
    .await
    .expect("test session snapshot read")
}

pub struct SessionReadInputs<'a> {
    pub transcript_store: Option<&'a ClientStore>,
    pub canonical_dependencies: Option<&'a CanonicalTranscriptDependencies>,
    pub context_store: Option<&'a ClientStore>,
    pub prompt_ownership:
        Option<&'a gents_observe::client_projection::query::RequestPromptOwnership>,
    pub context_totals_exact: bool,
    pub include_live_tail: bool,
    pub request_projection: Option<&'a [AgentRequestRow]>,
    pub turn_targets: &'a [gents_protocol::served_target::ServedTurn],
}

pub async fn build_session_snapshot_for_node_with_transcript(
    core: &ClientRuntime,
    access: &ConfigAccess,
    node_did: Option<&str>,
    session_id: &str,
    preferred_request_id: Option<&str>,
    inputs: SessionReadInputs<'_>,
) -> anyhow::Result<Option<DesktopSessionSnapshot>> {
    let live = load_session_live_reads(
        core,
        access,
        node_did,
        session_id,
        inputs.request_projection,
        inputs.include_live_tail,
    )
    .await?;
    build_session_snapshot_from_live_reads(
        access,
        node_did,
        session_id,
        preferred_request_id,
        inputs,
        live,
    )
    .await
}

pub struct SessionLiveReads {
    store: gents_observe::client_projection::store::SharedClientStore,
    projection_revision: gents_observe::client_projection::observe::StoreProjectionRevision,
    pending_queue: Option<(Vec<crate::types::PendingQueueEntryView>, Vec<String>)>,
    loaded_context: Option<LoadedRequestContext>,
}

fn session_requester<'store>(
    store: &'store ClientStore,
    node_did: Option<&str>,
    session_id: &str,
) -> Option<Option<&'store str>> {
    node_did.and_then(|node_did| {
        store
            .sessions
            .iter()
            .find(|session| session.node_did == node_did && session.session_id == session_id)
            .map(|session| session.requester_did.as_deref())
    })
}

/// Captures the node's store and its revision together when called, so a
/// caller that merges the selected request patch must call this after the
/// merge.
pub async fn load_session_live_reads(
    core: &ClientRuntime,
    access: &ConfigAccess,
    node_did: Option<&str>,
    session_id: &str,
    request_projection: Option<&[AgentRequestRow]>,
    include_live_tail: bool,
) -> anyhow::Result<SessionLiveReads> {
    let (store, projection_revision) = core
        .stores()
        .snapshot_with_revision(node_did.unwrap_or_default());
    let observed_queue_ids = pending_queue_doc_ids(
        request_projection.unwrap_or(&store.requests),
        node_did,
        session_id,
    );
    let pending_read = async {
        let node_did = match node_did {
            Some(node_did)
                if include_live_tail && core.session_unreadable_reason(node_did).is_none() =>
            {
                node_did
            }
            _ => return Ok(None),
        };
        match core
            .pending_user_queue_projection(node_did, session_id, &observed_queue_ids)
            .await
        {
            Ok(projection) => Ok(Some((
                projection
                    .pending
                    .entries
                    .into_iter()
                    .map(|entry| crate::types::PendingQueueEntryView {
                        request_doc_id: entry.request_doc_id,
                        request_id: entry.request_id.clone(),
                        content: entry.content,
                        selected_skill_ids: (!entry.selected_skill_ids.is_empty())
                            .then_some(entry.selected_skill_ids),
                        captured_context: (!entry.captured_context.is_empty())
                            .then_some(entry.captured_context),
                        attachments: (!entry.attachments.is_empty()).then_some(entry.attachments),
                        editable: entry.editable,
                        steerable: entry.steerable,
                        edit_group: entry.edit_group,
                    })
                    .collect(),
                projection.arrival_order,
            ))),
            Err(error) if error.permission_denied() => Err(error),
            Err(error) => {
                tracing::warn!(session_id, node_did, error = %error, "pending queue unavailable");
                Ok(None)
            }
        }
    };
    let context_read = async {
        let (Some(node_did), Some(requester_did)) =
            (node_did, session_requester(&store, node_did, session_id))
        else {
            return Ok(None);
        };
        match load_latest_session_request_context(access, node_did, requester_did, session_id).await
        {
            Ok(context) => Ok(context),
            Err(error) if error.permission_denied() => Err(error),
            Err(error) => {
                tracing::warn!(
                    target: "gents_desktop::chat",
                    node_did,
                    session_id,
                    error = %error,
                    "loading latest session context accounting failed"
                );
                Ok(None)
            }
        }
    };
    let (pending_queue, loaded_context) = nuclei::join!(pending_read, context_read);
    let pending_queue = pending_queue?;
    let loaded_context = loaded_context?;
    Ok(SessionLiveReads {
        store,
        projection_revision,
        pending_queue,
        loaded_context,
    })
}

pub async fn build_session_snapshot_from_live_reads(
    access: &ConfigAccess,
    node_did: Option<&str>,
    session_id: &str,
    preferred_request_id: Option<&str>,
    inputs: SessionReadInputs<'_>,
    live: SessionLiveReads,
) -> anyhow::Result<Option<DesktopSessionSnapshot>> {
    let SessionReadInputs {
        transcript_store,
        canonical_dependencies,
        context_store,
        prompt_ownership,
        context_totals_exact,
        include_live_tail,
        request_projection,
        turn_targets,
    } = inputs;
    let SessionLiveReads {
        store,
        projection_revision,
        pending_queue,
        loaded_context,
    } = live;
    let session_requester = session_requester(&store, node_did, session_id);
    let mut snapshot = build_session_snapshot_from_store_for_node_with_transcript(
        SessionProjection {
            store: store.as_ref(),
            transcript_store: transcript_store.unwrap_or(store.as_ref()),
            context_store: context_store.or(transcript_store).unwrap_or(store.as_ref()),
            canonical_dependencies,
            prompt_ownership,
            request_projection,
            transcript_is_bounded: transcript_store.is_some(),
            context_totals_exact,
            pending_owner_known: context_totals_exact,
            include_live_tail,
            turn_targets,
        },
        node_did,
        session_id,
        preferred_request_id,
    );
    if let Some(snapshot) = snapshot.as_mut() {
        let transcript = transcript_store.unwrap_or(store.as_ref());
        let history_read = async {
            match (node_did, session_requester) {
                (Some(node_did), Some(requester_did)) => load_context_history_on(
                    access,
                    session_id,
                    node_did,
                    requester_did,
                    &transcript.transcript_messages,
                )
                .await
                .map(Some),
                _ => Ok(None),
            }
        };
        let (provenance, outcomes, history) = nuclei::join!(
            goal_provenance::observe_snapshot(
                access,
                request_projection.unwrap_or(&store.requests),
                &transcript.transcript_messages,
                canonical_dependencies,
                snapshot,
            ),
            load_job_outcomes(access, snapshot, &transcript.tool_calls),
            history_read,
        );
        goal_provenance::apply(provenance?, snapshot);
        apply_job_outcomes(snapshot, &outcomes?);
        if let Some(context) = loaded_context {
            attach_last_request_context(
                snapshot,
                context.request_id,
                context.call_id,
                context.call_sequence,
                context.accounting,
            )
        }
        if let Some(history) = history? {
            let history = history.attach(&mut snapshot.timeline_items);
            if let Some(compactions) = history.compactions {
                snapshot.context.session_compaction_count =
                    Some(i64::try_from(compactions.len()).unwrap_or(i64::MAX));
                snapshot.context.compactions = compactions;
            }
            snapshot.context.request_reduction_history_loaded = history.reductions_loaded;
        }
        snapshot.projection_revision = Some(SessionProjectionRevisionView {
            store_version: projection_revision.store_version,
            provenance_version: projection_revision.provenance_version,
        });
        let (pending_queue, arrival_order) = pending_queue.unzip();
        snapshot.pending_queue = pending_queue;
        if let Some(arrivals) = arrival_order {
            order_queued_turns(snapshot, &arrivals);
        }
    }
    Ok(snapshot)
}

/// What a read's context history found: the session's compactions, oldest
/// first, when they loaded, and whether the reductions of the read's requests
/// did.
pub(crate) struct ContextHistory {
    pub(crate) compactions: Option<Vec<SessionCompactionView>>,
    pub(crate) reductions_loaded: bool,
}

#[cfg(test)]
pub(super) async fn attach_context_history_rows_on(
    access: &dyn ConfigRead,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    messages: &[TranscriptMessageRow],
    items: &mut Vec<RenderedTimelineItem>,
) -> anyhow::Result<ContextHistory> {
    Ok(
        load_context_history_on(access, session_id, node_did, requester_did, messages)
            .await?
            .attach(items),
    )
}

struct LoadedContextHistory {
    page_sequences: RapidHashSet<i64>,
    compactions: Option<Vec<gents_protocol::row::CompactionEntryRow>>,
    reductions: Option<Vec<LoadedReduction>>,
    history: Option<Vec<LoadedRequestContext>>,
    starts: RapidHashMap<String, i64>,
    reductions_loaded: bool,
}

async fn load_context_history_on(
    access: &dyn ConfigRead,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    messages: &[TranscriptMessageRow],
) -> anyhow::Result<LoadedContextHistory> {
    let page_sequences = messages
        .iter()
        .map(|row| i64::from(row.message.sequence))
        .collect::<RapidHashSet<_>>();
    let request_doc_ids = page_request_doc_ids(messages);
    let (compactions_and_reductions, context_history) = nuclei::join!(
        request_context::load_session_compactions_and_reductions(
            access,
            node_did,
            session_id,
            requester_did,
        ),
        request_context::load_session_request_context_history(
            access,
            node_did,
            session_id,
            requester_did,
            &request_doc_ids,
        ),
    );
    let (compactions, reductions) = match compactions_and_reductions {
        Ok((entries, reductions)) => (Some(entries), Some(reductions)),
        Err(error) if error.permission_denied() => return Err(error),
        Err(error) => {
            tracing::warn!(
                target: "gents_desktop::chat",
                session_id,
                node_did,
                error = %error,
                "loading session compaction history failed"
            );
            (None, None)
        }
    };
    let (history, request_starts, reductions_loaded) = match context_history {
        Ok(history) => (Some(history.entries), history.request_starts, true),
        Err(error) if error.permission_denied() => return Err(error),
        Err(error) => {
            tracing::warn!(
                target: "gents_desktop::chat",
                session_id,
                node_did,
                error = %error,
                "loading page context reduction history failed"
            );
            (None, RapidHashMap::new(), false)
        }
    };
    let mut starts = RapidHashMap::new();
    let mut off_page = Vec::new();
    if let Some(entries) = &compactions {
        for entry in entries {
            if let Some(doc_id) = entry.request_doc_id.as_deref().filter(|id| !id.is_empty()) {
                if let Some(&start) = request_starts.get(doc_id) {
                    starts.insert(entry.compaction_key.clone(), start);
                } else {
                    off_page.push(entry.clone());
                }
            }
        }
    }
    if !off_page.is_empty() {
        off_page.sort_by(|left, right| {
            entry_time(right)
                .cmp(&entry_time(left))
                .then_with(|| right.sequence.cmp(&left.sequence))
                .then_with(|| right.compaction_key.cmp(&left.compaction_key))
        });
        off_page.truncate(5);
        match request_context::load_compaction_request_starts(
            access,
            node_did,
            session_id,
            requester_did,
            &off_page,
        )
        .await
        {
            Ok(extra_starts) => starts.extend(extra_starts),
            Err(error) if error.permission_denied() => return Err(error),
            Err(error) => {
                tracing::warn!(
                    target: "gents_desktop::chat",
                    session_id,
                    node_did,
                    error = %error,
                    "loading where session compactions ran failed"
                );
            }
        }
    }
    Ok(LoadedContextHistory {
        page_sequences,
        compactions,
        reductions,
        history,
        starts,
        reductions_loaded,
    })
}

impl LoadedContextHistory {
    fn attach(self, items: &mut Vec<RenderedTimelineItem>) -> ContextHistory {
        let Self {
            page_sequences,
            compactions,
            reductions,
            history,
            starts,
            reductions_loaded,
        } = self;
        let markers = compactions
            .iter()
            .flat_map(|entries| session_compaction_markers(entries, &starts, &page_sequences, true))
            .chain(
                reductions.iter().flat_map(|reductions| {
                    reduction_compaction_markers(reductions, &page_sequences)
                }),
            )
            .collect::<Vec<_>>();
        attach_compaction_markers(items, markers);
        let compactions = compactions
            .map(|entries| session_compaction_views(&entries, &starts, reductions.as_deref()));
        if let Some(history) = history {
            attach_context_reduction_timeline_events(
                items,
                history,
                &page_sequences,
                reductions.is_some(),
            );
        }
        ContextHistory {
            compactions,
            reductions_loaded,
        }
    }
}

/// Page-bounded compaction and context-reduction markers for transcript-page
/// reads that discard session-wide `ContextHistory`.
pub(crate) async fn attach_page_context_markers(
    access: &ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    messages: &[TranscriptMessageRow],
    items: &mut Vec<RenderedTimelineItem>,
) -> anyhow::Result<()> {
    attach_page_context_markers_on(access, session_id, node_did, requester_did, messages, items)
        .await
}

pub(super) async fn attach_page_context_markers_on(
    access: &dyn ConfigRead,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    messages: &[TranscriptMessageRow],
    items: &mut Vec<RenderedTimelineItem>,
) -> anyhow::Result<()> {
    if messages.is_empty() {
        return Ok(());
    }
    let mut page_sequences = RapidHashSet::with_capacity(messages.len());
    let mut min_seq = i64::MAX;
    let mut max_seq = i64::MIN;
    for row in messages {
        let seq = i64::from(row.message.sequence);
        page_sequences.insert(seq);
        min_seq = min_seq.min(seq);
        max_seq = max_seq.max(seq);
    }
    let request_doc_ids = page_request_doc_ids(messages);
    let (compactions_and_reductions, context_history) = nuclei::join!(
        request_context::load_page_compactions_and_reductions(
            access,
            node_did,
            session_id,
            requester_did,
            &request_doc_ids,
            min_seq,
            max_seq,
        ),
        request_context::load_session_request_context_history(
            access,
            node_did,
            session_id,
            requester_did,
            &request_doc_ids,
        ),
    );
    let (compactions, reductions) = match compactions_and_reductions {
        Ok((entries, reductions)) => (Some(entries), Some(reductions)),
        Err(error) if error.permission_denied() => return Err(error),
        Err(error) => {
            tracing::warn!(
                target: "gents_desktop::chat",
                session_id,
                node_did,
                error = %error,
                "loading page compaction history failed"
            );
            (None, None)
        }
    };
    let (history, request_starts) = match context_history {
        Ok(history) => (Some(history.entries), history.request_starts),
        Err(error) if error.permission_denied() => return Err(error),
        Err(error) => {
            tracing::warn!(
                target: "gents_desktop::chat",
                session_id,
                node_did,
                error = %error,
                "loading page context reduction history failed"
            );
            (None, RapidHashMap::new())
        }
    };
    let starts = compactions
        .iter()
        .flatten()
        .filter_map(|entry| {
            let doc_id = entry
                .request_doc_id
                .as_deref()
                .filter(|id| !id.is_empty())?;
            let start = *request_starts.get(doc_id)?;
            Some((entry.compaction_key.clone(), start))
        })
        .collect::<RapidHashMap<_, _>>();
    let markers = compactions
        .iter()
        .flat_map(|entries| session_compaction_markers(entries, &starts, &page_sequences, false))
        .chain(
            reductions
                .iter()
                .flat_map(|reductions| reduction_compaction_markers(reductions, &page_sequences)),
        )
        .collect::<Vec<_>>();
    attach_compaction_markers(items, markers);
    if let Some(history) = history {
        attach_context_reduction_timeline_events(
            items,
            history,
            &page_sequences,
            reductions.is_some(),
        );
    }
    Ok(())
}

fn page_request_doc_ids(messages: &[TranscriptMessageRow]) -> Vec<String> {
    messages
        .iter()
        .filter_map(|row| row.message.request_doc_id.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn entry_time(entry: &gents_protocol::row::CompactionEntryRow) -> Option<DateTime<Utc>> {
    entry
        .created_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

/// The session's compactions of both kinds, oldest first. Without the
/// reductions, only the session entries are known.
fn session_compaction_views(
    entries: &[gents_protocol::row::CompactionEntryRow],
    starts: &RapidHashMap<String, i64>,
    reductions: Option<&[LoadedReduction]>,
) -> Vec<SessionCompactionView> {
    let mut views = entries
        .iter()
        .map(|entry| SessionCompactionView {
            message_sequence: session_compaction_anchor(entry, starts, true),
            ..session_compaction_view(entry)
        })
        .chain(
            reductions
                .unwrap_or_default()
                .iter()
                .map(|reduction| SessionCompactionView {
                    compaction_key: reduction.reduction_key.clone(),
                    sequence: None,
                    messages_compacted: reduction.messages_compacted.map(|value| value.max(0)),
                    original_tokens: reduction.original_tokens,
                    compacted_tokens: reduction.compacted_tokens,
                    created_at: reduction.created_at.clone(),
                    item_key: Some(reduction_item_key(&reduction.reduction_key)),
                    message_sequence: reduction.anchor_sequence,
                }),
        )
        .collect::<Vec<_>>();
    views.sort_by(|left, right| {
        compaction_time(left)
            .cmp(&compaction_time(right))
            .then_with(|| left.compaction_key.cmp(&right.compaction_key))
    });
    views
}

pub(super) fn session_compaction_view(
    entry: &gents_protocol::row::CompactionEntryRow,
) -> SessionCompactionView {
    SessionCompactionView {
        compaction_key: entry.compaction_key.clone(),
        sequence: entry.sequence,
        messages_compacted: entry.messages_compacted.map(|value| value.max(0)),
        original_tokens: entry.original_tokens,
        compacted_tokens: entry.compacted_tokens,
        created_at: entry.created_at.clone(),
        item_key: Some(session_compaction_item_key(&entry.compaction_key)),
        message_sequence: entry
            .compacted_through_sequence
            .filter(|sequence| *sequence >= 0),
    }
}

fn session_compaction_item_key(compaction_key: &str) -> String {
    format!("session-compaction:{compaction_key}")
}

fn reduction_item_key(reduction_key: &str) -> String {
    format!("request-compaction:{reduction_key}")
}

/// Session entries and reductions write `created_at` with different
/// precision, so they are compared as instants rather than as text.
fn compaction_time(view: &SessionCompactionView) -> Option<DateTime<Utc>> {
    view.created_at
        .as_deref()
        .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value.with_timezone(&Utc))
}

#[cfg(test)]
fn attach_reduction_compaction_timeline_events(
    items: &mut Vec<RenderedTimelineItem>,
    reductions: &[LoadedReduction],
    page_sequences: &RapidHashSet<i64>,
) {
    attach_compaction_markers(
        items,
        reduction_compaction_markers(reductions, page_sequences),
    );
}

fn reduction_compaction_markers(
    reductions: &[LoadedReduction],
    page_sequences: &RapidHashSet<i64>,
) -> Vec<(i64, RenderedTimelineItem)> {
    let mut markers = Vec::new();
    for reduction in reductions {
        let Some(sequence) = reduction
            .anchor_sequence
            .filter(|sequence| page_sequences.contains(sequence))
        else {
            continue;
        };
        let item = RenderedTimelineItem::SessionCompaction {
            item_key: reduction_item_key(&reduction.reduction_key),
            sequence,
            messages_compacted: reduction.messages_compacted.map(|value| value.max(0)),
            original_tokens: reduction.original_tokens,
            compacted_tokens: reduction.compacted_tokens,
            timestamp: reduction.created_at.clone(),
            summary: reduction
                .summary
                .clone()
                .filter(|summary| !summary.trim().is_empty()),
            files_read: None,
            files_modified: None,
        };
        markers.push((sequence, item));
    }
    markers
}

/// `compactions_shown` means the reductions loaded and each compaction already
/// has its own marker, so the summary counts only the repaired inputs.
fn attach_context_reduction_timeline_events(
    items: &mut Vec<RenderedTimelineItem>,
    history: Vec<LoadedRequestContext>,
    page_sequences: &RapidHashSet<i64>,
    compactions_shown: bool,
) {
    struct RequestSummary {
        sequence: i64,
        request_id: String,
        reductions: i64,
        compacted: i64,
        repaired: i64,
        latest_order: (Option<String>, i64, String),
        latest_estimate: i64,
        latest_timestamp: Option<String>,
    }
    let mut summaries = std::collections::BTreeMap::<String, RequestSummary>::new();
    for entry in history {
        let compacted = match entry.accounting.compaction_reason {
            gents_protocol::rendered_request::ContextCompactionReason::Compacted
                if compactions_shown =>
            {
                continue
            }
            gents_protocol::rendered_request::ContextCompactionReason::Compacted => true,
            gents_protocol::rendered_request::ContextCompactionReason::ProviderViewRepaired => {
                false
            }
            _ => continue,
        };
        let (Some(request_doc_id), Some(sequence)) = (entry.request_doc_id, entry.anchor_sequence)
        else {
            continue;
        };
        let order = (entry.queued_at.clone(), entry.call_sequence, entry.call_id);
        let summary = summaries
            .entry(request_doc_id)
            .or_insert_with(|| RequestSummary {
                sequence,
                request_id: entry.request_id.clone(),
                reductions: 0,
                compacted: 0,
                repaired: 0,
                latest_order: (None, i64::MIN, String::new()),
                latest_estimate: 0,
                latest_timestamp: None,
            });
        summary.reductions = summary.reductions.saturating_add(1);
        if compacted {
            summary.compacted = summary.compacted.saturating_add(1);
        } else {
            summary.repaired = summary.repaired.saturating_add(1);
        }
        if order > summary.latest_order {
            summary.latest_order = order;
            summary.latest_estimate =
                i64::try_from(entry.accounting.estimated_input_tokens).unwrap_or(i64::MAX);
            summary.latest_timestamp = entry.queued_at;
        }
    }
    for (request_doc_id, summary) in summaries {
        if !page_sequences.contains(&summary.sequence) {
            continue;
        }
        let sequence = summary.sequence;
        let item = RenderedTimelineItem::RequestContextReductionSummary {
            item_key: format!("request-context-reduction:{request_doc_id}"),
            sequence,
            request_doc_id,
            request_id: summary.request_id,
            reduction_count: summary.reductions,
            compacted_count: summary.compacted,
            repaired_count: summary.repaired,
            latest_estimated_input_tokens: Some(summary.latest_estimate),
            latest_timestamp: summary.latest_timestamp,
        };
        insert_timeline_item_by_sequence(items, item, summary.sequence);
    }
}

const JOB_OUTCOME_SEGMENTS_PER_QUERY: usize = 32;

struct FailedJobTarget {
    tool_call_id: String,
    doc_id: String,
    request_doc_id: String,
    node_did: String,
    session_id: String,
    requester_did: Option<String>,
}

fn validate_failed_job_row(session_id: &str, row: &AgentToolCallRow) -> Option<FailedJobTarget> {
    let parse_epoch_ms = |stamp: &str| {
        chrono::DateTime::parse_from_rfc3339(stamp)
            .ok()
            .and_then(|parsed| u64::try_from(parsed.timestamp_millis()).ok())
    };
    let doc_id = row.doc_id.as_deref().filter(|id| !id.is_empty())?;
    let request_doc_id = row.request_doc_id.as_deref().filter(|id| !id.is_empty())?;
    let node_did = row.node_did.as_deref().filter(|id| !id.is_empty())?;
    let row_session_id = row.session_id.as_deref().filter(|id| *id == session_id)?;
    let tool_call_id = row.tool_call_id.as_deref().filter(|id| !id.is_empty())?;
    let _request_id = row.request_id.as_deref()?;
    let _pin = row.job_pin.as_ref()?;
    let _lifecycle = row
        .lifecycle_state
        .as_deref()
        .and_then(gents_protocol::tool_call::ToolCallState::from_persisted)?;
    let _started_at = row.started_at.as_deref().and_then(parse_epoch_ms)?;
    if let Some(completed_at) = row.completed_at.as_deref() {
        parse_epoch_ms(completed_at)?;
    }
    Some(FailedJobTarget {
        tool_call_id: tool_call_id.to_owned(),
        doc_id: doc_id.to_owned(),
        request_doc_id: request_doc_id.to_owned(),
        node_did: node_did.to_owned(),
        session_id: row_session_id.to_owned(),
        requester_did: row.requester_did.clone(),
    })
}

#[cfg(test)]
async fn fill_job_outcomes(
    access: &dyn ConfigRead,
    snapshot: &mut DesktopSessionSnapshot,
    tool_rows: &[AgentToolCallRow],
) -> anyhow::Result<()> {
    let outcomes = load_job_outcomes(access, snapshot, tool_rows).await?;
    apply_job_outcomes(snapshot, &outcomes);
    Ok(())
}

/// The sync builder holds no `ConfigRead`, so a failed or timed-out job
/// row's outcome is read here, once per tool call.
async fn load_job_outcomes(
    access: &dyn ConfigRead,
    snapshot: &DesktopSessionSnapshot,
    tool_rows: &[AgentToolCallRow],
) -> anyhow::Result<RapidHashMap<String, JobOutcome>> {
    let ended =
        |state: Option<JobState>| matches!(state, Some(JobState::Failed | JobState::TimedOut));
    let mut call_ids = snapshot
        .tool_calls
        .iter()
        .filter(|tool| ended(tool.job_state))
        .filter_map(|tool| tool.tool_call_id.clone())
        .collect::<Vec<_>>();
    for item in &snapshot.timeline_items {
        if let RenderedTimelineItem::ToolGroup { tools, .. } = item {
            call_ids.extend(
                tools
                    .iter()
                    .filter(|tool| ended(tool.job_state))
                    .filter_map(|tool| tool.tool_call_id.clone()),
            );
        }
    }
    call_ids.sort();
    call_ids.dedup();
    let mut outcomes = RapidHashMap::new();
    if !call_ids.is_empty() {
        let mut by_call_id = RapidHashMap::with_capacity(tool_rows.len());
        for row in tool_rows {
            if row.session_id.as_deref() == Some(snapshot.session_id.as_str()) {
                if let Some(call_id) = row.tool_call_id.as_deref() {
                    by_call_id.entry(call_id).or_insert(row);
                }
            }
        }
        let mut targets = Vec::with_capacity(call_ids.len());
        for tool_call_id in &call_ids {
            match by_call_id
                .get(tool_call_id.as_str())
                .and_then(|row| validate_failed_job_row(&snapshot.session_id, row))
            {
                Some(target) => targets.push(target),
                None => tracing::warn!(
                    session_id = %snapshot.session_id,
                    tool_call_id,
                    "job outcome unavailable"
                ),
            }
        }
        let views = targets
            .iter()
            .map(|target| {
                let mut view = gents_session::views::transcript::SegmentRows::new(
                    gents_session::views::transcript::Scope::Session(
                        gents_protocol::session::SessionScope {
                            node_did: target.node_did.clone(),
                            session_id: target.session_id.clone(),
                            requester_did: target.requester_did.clone(),
                        },
                    ),
                );
                view.request_doc_ids = Some(vec![target.request_doc_id.clone()]);
                view.sources = vec![gents_protocol::output::OutputSource::ToolCall {
                    tool_call_doc_id: target.doc_id.clone(),
                }];
                view
            })
            .collect::<Vec<_>>();
        for (target_chunk, view_chunk) in targets
            .chunks(JOB_OUTCOME_SEGMENTS_PER_QUERY)
            .zip(views.chunks(JOB_OUTCOME_SEGMENTS_PER_QUERY))
        {
            let batches = match gents_store::views::read_views(access, view_chunk).await {
                Ok(batches) => batches,
                Err(error) if TransactionFailure::permission_denied(&error) => {
                    return Err(gents_store::client_error::BridgeError::new(
                        gents_store::client_error::BridgeErrorCode::PermissionDenied,
                        "Access was denied. Check this client's permissions with the runtime owner.",
                    )
                    .into());
                }
                Err(error) => {
                    tracing::warn!(
                        session_id = %snapshot.session_id,
                        error = %error,
                        "job outcome unavailable"
                    );
                    break;
                }
            };
            for (target, rows) in target_chunk.iter().zip(batches) {
                let canonical = rows
                    .into_iter()
                    .map(gents_session::views::transcript::SegmentRow::into_canonical)
                    .collect::<Vec<_>>();
                match gents_session::session::tool_output_rows::canonical_tool_output_from_rows(
                    canonical,
                    &target.doc_id,
                    &target.request_doc_id,
                ) {
                    Ok(
                        gents_session::session::tool_output_rows::CanonicalToolOutputObservation::Closed(
                            text,
                        ),
                    ) => {
                        let output: serde_json::Value =
                            serde_json::from_str(&text).unwrap_or(serde_json::Value::Null);
                        let field = |name| {
                            output
                                .get(name)
                                .and_then(serde_json::Value::as_str)
                                .map(str::to_owned)
                        };
                        if let Some((code, message)) = field("code").zip(field("message")) {
                            outcomes.insert(
                                target.tool_call_id.clone(),
                                JobOutcome { code, message },
                            );
                        }
                    }
                    Ok(
                        gents_session::session::tool_output_rows::CanonicalToolOutputObservation::Open(
                            _,
                        ),
                    ) => {}
                    Err(error) => tracing::warn!(
                        session_id = %snapshot.session_id,
                        tool_call_id = %target.tool_call_id,
                        error = %error,
                        "job outcome unavailable"
                    ),
                }
            }
        }
    }
    Ok(outcomes)
}

/// Fills every job row's outcome and next calls, once per tool call, on both
/// the flat rows and the rendered groups.
fn apply_job_outcomes(
    snapshot: &mut DesktopSessionSnapshot,
    outcomes: &RapidHashMap<String, JobOutcome>,
) {
    let session_id = snapshot.session_id.as_str();
    for tool in &mut snapshot.tool_calls {
        if let Some((outcome, next_calls)) = job_row_fill(
            session_id,
            tool.tool_call_id.as_deref(),
            tool.job_state,
            outcomes,
        ) {
            tool.job_outcome = outcome;
            tool.job_next_calls = next_calls;
        }
    }
    for item in &mut snapshot.timeline_items {
        if let RenderedTimelineItem::ToolGroup { tools, .. } = item {
            for tool in tools {
                if let Some((outcome, next_calls)) = job_row_fill(
                    session_id,
                    tool.tool_call_id.as_deref(),
                    tool.job_state,
                    outcomes,
                ) {
                    tool.job_outcome = outcome;
                    tool.job_next_calls = next_calls;
                }
            }
        }
    }
}

#[cfg(test)]
pub(super) fn attach_session_compaction_timeline_events(
    items: &mut Vec<RenderedTimelineItem>,
    entries: &[gents_protocol::row::CompactionEntryRow],
    page_sequences: &RapidHashSet<i64>,
) {
    attach_compaction_markers(
        items,
        session_compaction_markers(entries, &RapidHashMap::new(), page_sequences, true),
    );
}

/// A start-of-request compaction is drawn where it happened: after the first
/// message of the request it ran for. Without that request (a fork's copy),
/// it falls back to the last message it compacted when `allow_request_through_fallback`
/// allows off-page request entries without resolved starts to fall back.
fn session_compaction_anchor(
    entry: &gents_protocol::row::CompactionEntryRow,
    starts: &RapidHashMap<String, i64>,
    allow_request_through_fallback: bool,
) -> Option<i64> {
    if let Some(&start) = starts.get(&entry.compaction_key) {
        return Some(start).filter(|sequence| *sequence >= 0);
    }
    if !allow_request_through_fallback
        && entry
            .request_doc_id
            .as_deref()
            .is_some_and(|id| !id.is_empty())
    {
        return None;
    }
    entry
        .compacted_through_sequence
        .filter(|sequence| *sequence >= 0)
}

fn session_compaction_markers(
    entries: &[gents_protocol::row::CompactionEntryRow],
    starts: &RapidHashMap<String, i64>,
    page_sequences: &RapidHashSet<i64>,
    allow_request_through_fallback: bool,
) -> Vec<(i64, RenderedTimelineItem)> {
    let mut markers = Vec::new();
    for entry in entries {
        let Some(sequence) =
            session_compaction_anchor(entry, starts, allow_request_through_fallback)
                .filter(|sequence| page_sequences.contains(sequence))
        else {
            continue;
        };
        let item = RenderedTimelineItem::SessionCompaction {
            item_key: session_compaction_item_key(&entry.compaction_key),
            sequence,
            messages_compacted: entry.messages_compacted.map(|value| value.max(0)),
            original_tokens: entry.original_tokens,
            compacted_tokens: entry.compacted_tokens,
            timestamp: entry.created_at.clone(),
            summary: entry
                .summary
                .clone()
                .filter(|summary| !summary.trim().is_empty()),
            files_read: compaction_files(entry.files_read.as_deref()),
            files_modified: compaction_files(entry.files_modified.as_deref()),
        };
        markers.push((sequence, item));
    }
    markers
}

/// Compactions are drawn after the message they cover through; two after the
/// same message (one at a request's start and one between model calls of
/// another) read in the order they happened.
fn attach_compaction_markers(
    items: &mut Vec<RenderedTimelineItem>,
    mut markers: Vec<(i64, RenderedTimelineItem)>,
) {
    let time = |item: &RenderedTimelineItem| match item {
        RenderedTimelineItem::SessionCompaction { timestamp, .. } => timestamp
            .as_deref()
            .and_then(|value| DateTime::parse_from_rfc3339(value).ok())
            .map(|value| value.with_timezone(&Utc)),
        _ => None,
    };
    markers.sort_by(|(left_at, left), (right_at, right)| {
        left_at
            .cmp(right_at)
            .then_with(|| time(left).cmp(&time(right)))
    });
    for (sequence, item) in markers {
        insert_timeline_item_by_sequence(items, item, sequence);
    }
}

/// The compaction entry keeps its file lists as JSON arrays in a string field.
fn compaction_files(json: Option<&str>) -> Option<Vec<String>> {
    json.and_then(|json| serde_json::from_str::<Vec<String>>(json).ok())
        .filter(|files| !files.is_empty())
}

fn job_row_fill(
    session_id: &str,
    tool_call_id: Option<&str>,
    state: Option<JobState>,
    outcomes: &RapidHashMap<String, JobOutcome>,
) -> Option<(Option<JobOutcome>, Vec<String>)> {
    let (state, tool_call_id) = (state?, tool_call_id?);
    let outcome = outcomes.get(tool_call_id).cloned();
    let next_calls =
        gents_protocol::job::next_calls(state, &format!("{session_id}:{tool_call_id}"));
    Some((outcome, next_calls))
}

/// The session's pending requests in `rows`, as the ids whose arrival
/// order the runtime reports. `rows` must be the rows the queued turns are
/// projected from: ordering keeps only the turns it has ids for, so ids
/// from a local store that has not yet seen a queued request, such as an
/// edit's replacement, drop that turn while the pending queue lists it.
pub(super) fn pending_queue_doc_ids(
    rows: &[AgentRequestRow],
    node_did: Option<&str>,
    session_id: &str,
) -> Vec<String> {
    rows.iter()
        .filter(|row| {
            row.node_did.as_deref() == node_did
                && row.session_id.as_deref() == Some(session_id)
                && matches!(
                    row.lifecycle_state,
                    Some(
                        RequestLifecycleState::Pending
                            | RequestLifecycleState::WorkspaceBindingPending
                    )
                )
        })
        .filter_map(|row| row.doc_id.clone())
        .collect()
}

pub(super) fn order_queued_turns(snapshot: &mut DesktopSessionSnapshot, arrivals: &[String]) {
    let queued = std::mem::take(&mut snapshot.queued_turns)
        .into_iter()
        .filter_map(|turn| Some((turn.request_doc_id.clone()?, turn)))
        .collect::<RapidHashMap<_, _>>();
    snapshot.queued_turns = arrivals
        .iter()
        .filter_map(|id| queued.get(id).cloned())
        .collect();
}

#[cfg(test)]
#[path = "session/tests/job_rows.rs"]
mod job_rows_tests;
#[cfg(test)]
#[path = "session/tests/request_context.rs"]
mod request_context_tests;
#[cfg(test)]
#[path = "session/tests/retry_eligibility.rs"]
mod retry_eligibility_tests;

#[cfg(test)]
mod paging_coverage_tests {
    use super::*;
    use gents_observe::client_projection::store::ClientStoreRows;

    #[test]
    fn many_reduction_rows_collapse_to_one_request_summary_that_pages() {
        let store = ClientStore::from_rows(ClientStoreRows {
            sessions: vec![gents_protocol::session::AgentSession {
                session_id: "session".into(),
                node_did: "node".into(),
                requester_did: None,
                agent_did: "agent".into(),
                created_at: "2026-10-21T00:00:00Z".into(),
                closed_at: None,
                archived_at: None,
                archive_revision: 0,
                stopped_at: None,
                title: None,
                tags: Vec::new(),
                provenance: None,
                observation: None,
            }],
            ..ClientStoreRows::default()
        });
        let mut snapshot = build_session_snapshot_from_store(&store, "session", None).unwrap();
        let history = (0..81)
            .map(|index| LoadedRequestContext {
                request_id: "request-logical".into(),
                request_doc_id: Some("AgentRequest/physical".into()),
                anchor_sequence: Some(1),
                call_id: format!("call-{index}"),
                call_sequence: index,
                queued_at: Some(format!(
                    "2026-10-21T00:{:02}:{:02}Z",
                    index / 60,
                    index % 60
                )),
                accounting: gents_protocol::rendered_request::ContextAccounting {
                    accounting_version:
                        gents_protocol::rendered_request::CONTEXT_ACCOUNTING_VERSION,
                    history_stubbing: Default::default(),
                    turn_index: index as usize,
                    attempt: 0,
                    estimator: "test".into(),
                    components: gents_protocol::rendered_request::ContextInputComponents {
                        messages: 100,
                        documents: 0,
                        tool_schemas: 0,
                        additional_parameters: 0,
                        output_schema: 0,
                    },
                    estimated_input_tokens: 100,
                    raw_estimated_input_tokens: None,
                    input_calibration_basis_points: None,
                    anchored_input_tokens: None,
                    context_window: 1_000,
                    compaction_threshold_basis_points: 8000,
                    compaction_threshold_tokens: 800,
                    configured_max_output_tokens: None,
                    effective_max_output_tokens: None,
                    compaction_reason:
                        gents_protocol::rendered_request::ContextCompactionReason::Compacted,
                    pre_compaction_input_tokens: Some(900),
                },
            })
            .collect();
        attach_context_reduction_timeline_events(
            &mut snapshot.timeline_items,
            history,
            &rapidhash::RapidHashSet::from_iter([1]),
            false,
        );
        assert!(matches!(
            snapshot.timeline_items.as_slice(),
            [RenderedTimelineItem::RequestContextReductionSummary {
                reduction_count: 81,
                compacted_count: 81,
                ..
            }]
        ));
        snapshot
            .timeline_items
            .push(RenderedTimelineItem::AssistantMessage {
                request_turn: None,
                item_key: "assistant-2".into(),
                request_id: None,
                sequence: Some(2),
                content: None,
                reasoning: None,
                timestamp: None,
                reconstruction: MessageReconstructionView {
                    state: ReconstructionState::Ready,
                    error: None,
                    denied_dependency_doc_id: None,
                },
            });
        let mut newest = snapshot;
        apply_session_timeline_page(&mut newest, Some(1)).unwrap();
        let cursor = newest.timeline_page.unwrap().oldest_item_key.unwrap();
        assert_eq!(cursor, "assistant-2");
    }

    #[test]
    fn paged_pending_prompt_uses_lean_read_coverage() {
        gents_lean_vocab::families::contracts_tip_coverage::replay(|case| {
            let mut rows = ClientStoreRows {
                requests: vec![AgentRequestRow {
                    doc_id: Some("request-doc".into()),
                    request_id: "request".into(),
                    session_id: Some("session".into()),
                    node_did: Some("node".into()),
                    purpose: Some(gents_protocol::request_admission::RequestPurpose::Normal),
                    content: Some("hello".into()),
                    lifecycle_state: Some(RequestLifecycleState::Processing),
                    ..Default::default()
                }],
                ..Default::default()
            };
            if case.materialized {
                rows.transcript_messages.push(TranscriptMessageRow {
                    doc_id: "prompt-doc".into(),
                    message: serde_json::from_value(serde_json::json!({
                        "message_key":"authored:request-doc:prompt", "session_id":"session",
                        "node_did":"node", "request_doc_id":"request-doc", "sequence":0,
                        "role":"user", "outcome":"complete", "blocks":[],
                        "publication":{"kind":"request_execution","execution_generation":"generation"},
                        "created_at":"2026-09-30T00:00:00Z"
                    })).unwrap(),
                });
            }
            let store = ClientStore::from_rows(rows);
            let mut ownership =
                gents_observe::client_projection::query::RequestPromptOwnership::default();
            if case.known {
                let doc = if case.observed_request == 1 {
                    "request-doc"
                } else {
                    "other-request-doc"
                };
                ownership.by_request_doc_id.insert(
                    doc.into(),
                    gents_observe::client_projection::query::RequestPromptFact {
                        node_did: "node".into(),
                        session_id: "session".into(),
                        requester_did: None,
                        materialized: case.materialized,
                        first_sequence: None,
                    },
                );
            }
            let page = ClientStore::default();
            let snapshot = build_session_snapshot_from_store_for_node_with_transcript(
                SessionProjection {
                    store: &store,
                    transcript_store: &page,
                    context_store: &store,
                    canonical_dependencies: None,
                    prompt_ownership: Some(&ownership),
                    request_projection: None,
                    transcript_is_bounded: true,
                    context_totals_exact: case.complete,
                    pending_owner_known: false,
                    include_live_tail: true,
                    turn_targets: &[],
                },
                Some("node"),
                "session",
                Some("request"),
            )
            .unwrap();
            assert_eq!(
                snapshot.context.transcript_totals_exact,
                Some(case.complete)
            );
            gents_lean_vocab::families::contracts_tip_coverage::TipCoverageOutput {
                pending: snapshot.pending_turn.is_some(),
            }
        });
    }
}
