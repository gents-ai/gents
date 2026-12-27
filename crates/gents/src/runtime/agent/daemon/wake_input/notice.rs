use anyhow::{Context, Result};
use gents_protocol::{
    background_completion::CompletionNotice,
    message::Message,
    row::{AgentRequest, AgentRequestRow},
    tool_names::AGENT_TOOL_NAME,
};
use gents_session::session::SequencedMessage;
use gents_store::config_client::ConfigAccess;
use gents_toolcalls::{
    background::caused::{observe_caused_request, CausedObservation},
    call::lifecycle::ToolCallLifecycle,
};
use serde_json::json;

use super::TaggedMessage;

struct View {
    action: &'static str,
    basis: &'static str,
    stale: &'static str,
    show_answer: bool,
}

fn view(
    acknowledged: bool,
    delegated: bool,
    completed: bool,
    assignment: &str,
    superseded: bool,
    recovering: bool,
) -> View {
    let stale = if superseded || recovering {
        "yes"
    } else {
        "unknown"
    };
    let show_answer = delegated && completed && !acknowledged && !superseded && !recovering;
    let (action, basis) = if acknowledged {
        ("none_indicated", "acknowledged")
    } else if superseded {
        ("none_indicated", "superseded")
    } else if recovering {
        ("none_indicated", "retry")
    } else if delegated && assignment == "blocked" {
        ("required", "goal_blocked")
    } else if completed && delegated && assignment == "complete" {
        ("none_indicated", "goal_complete")
    } else {
        ("unknown", "terminal")
    };
    View {
        action,
        basis,
        stale,
        show_answer,
    }
}

pub(in crate::runtime::agent::daemon) async fn project_history(
    access: &ConfigAccess,
    request: &AgentRequest,
    cutoff: Option<u32>,
    current: &[TaggedMessage],
    rows: &mut [SequencedMessage],
) -> Result<()> {
    if !rows.iter().any(|row| row.completion_notice.is_some()) {
        return Ok(());
    }
    let acknowledged = access.transact_readonly("request.completion_history", |txn| {
        Box::pin(gents_session::request::lifecycle::wake_eligibility::load_acknowledged_notifications_in_txn(
            txn, &request.node_did, &request.session_id, request.requester_did.as_deref(),
            Some(&request.doc_id), None, cutoff,
        ))
    }).await?;
    for row in rows {
        let Some(notice) = row.completion_notice.as_ref() else {
            continue;
        };
        if let Some(fresh) = current
            .iter()
            .find(|fresh| fresh.physical_header.as_deref() == Some(row.document_id.as_str()))
        {
            row.message = fresh.message.clone();
            continue;
        }
        let consumed = acknowledged.is_consumed(&notice.key, u64::from(row.sequence));
        row.message = project(access, request, notice, &row.message, consumed).await?;
    }
    Ok(())
}

async fn child(
    access: &ConfigAccess,
    request: &AgentRequest,
    notice: &CompletionNotice,
) -> Result<Option<AgentRequestRow>> {
    let node = access
        .local_node()
        .context("completion notice needs local access")?;
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(request.agent_did.as_str()),
        "completion notice actor mismatch"
    );
    let actor = identity::Did::new(request.agent_did.clone())?;
    let Some(call) = ToolCallLifecycle::load_by_doc_id_as(
        node.clone(),
        actor,
        &notice.tool_call_doc_id,
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
    )
    .await?
    else {
        return Ok(None);
    };
    if call.tool_call_id() != notice.metadata.tool_call_id {
        return Ok(None);
    }
    match observe_caused_request(node, &call).await? {
        CausedObservation::Bound(child) => Ok(Some(*child)),
        CausedObservation::NotVisible | CausedObservation::Unbound(_) => Ok(None),
    }
}

async fn current_context(
    access: &ConfigAccess,
    request: &AgentRequest,
    notice: &CompletionNotice,
) -> Option<gents_observe::goal::CompletionContext> {
    let result = async {
        let Some(child) = child(access, request, notice).await? else {
            return Ok(None);
        };
        gents_observe::goal::load_completion_context(access, &child)
            .await
            .map(Some)
    }
    .await;
    result.unwrap_or_else(|error| {
        tracing::warn!(tool_call_doc_id = %notice.tool_call_doc_id, %error, "completion context is unavailable");
        None
    })
}

pub(super) async fn project(
    access: &ConfigAccess,
    request: &AgentRequest,
    notice: &CompletionNotice,
    publication: &Message,
    acknowledged: bool,
) -> Result<Message> {
    let meta = &notice.metadata;
    let delegated = meta.tool_name == AGENT_TOOL_NAME;
    let mut assignment = "unknown";
    let mut recovery = None;
    let mut superseded = false;
    let mut evidence = json!({
        "event": notice.key,
        "session_id": request.session_id,
        "tool_call_doc_id": notice.tool_call_doc_id,
        "reason": meta.reason,
    });
    if delegated && !acknowledged {
        if let Some(context) = current_context(access, request, notice).await {
            let child = context.child;
            evidence["request_id"] = json!(child.request_id);
            evidence["child_session_id"] = json!(child.session_id);
            if let Some(correlation) = child.caused_by_correlation.as_deref() {
                evidence["correlation"] = json!(correlation);
            }
            superseded = child.lifecycle_state
                == Some(gents_protocol::request_lifecycle::RequestLifecycleState::Superseded)
                && gents_session::request::lifecycle::folded_into(&child).is_none();
            if superseded {
                evidence["superseded_by"] = json!(child.superseded_by_request);
            }
            recovery = context.recovery;
            if let Some(next) = &recovery {
                evidence["recovery"] = json!({"request_id":next.request_id, "status":next.lifecycle_state, "owner":next.agent_did});
            }
            if let gents_observe::goal::RequestAssignmentObservation::Assigned(goal) =
                context.assignment
            {
                assignment = goal
                    .parsed_status()
                    .map_or("unknown", |status| status.as_str());
                evidence["goal_id"] = json!(goal.goal_id);
            }
        }
    }
    let view = view(
        acknowledged,
        delegated,
        meta.status == "completed",
        assignment,
        superseded,
        recovery.is_some(),
    );
    evidence["assignment"] = json!(assignment);
    evidence["stale"] = json!(view.stale);
    evidence["action"] = json!(view.action);
    evidence["basis"] = json!(view.basis);
    evidence["result"] = json!(if !view.show_answer {
        "omitted"
    } else if notice.truncated {
        "truncated"
    } else {
        "summary"
    });
    if view.show_answer {
        let text = publication
            .rag_text()
            .context("completion notice has no text")?;
        let answer = text
            .get(meta.result_start_byte as usize..meta.result_end_byte as usize)
            .context("completion notice has invalid result boundaries")?;
        evidence["answer"] = json!(answer);
    }
    Ok(Message::user(meta.provider_notice(&evidence)))
}

#[cfg(test)]
#[test]
fn notice_view_matches_lean() {
    use gents_lean_vocab::families::contracts_wake_notice_view as model;
    model::replay(|input| {
        let view = view(
            input.acknowledged,
            input.delegated,
            input.completed,
            &input.assignment,
            input.superseded,
            input.recovering,
        );
        model::NoticeView {
            action: view.action.to_owned(),
            basis: view.basis.to_owned(),
            stale: view.stale.to_owned(),
            show_answer: view.show_answer,
        }
    });
}
