use anyhow::{Context, Result};
use gents_protocol::{
    background_completion::CompletionNotice,
    message::Message,
    rendering::{provider_answer, NOTIFICATION_SUMMARY_BYTES},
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

use super::CurrentNotice;

struct View {
    action: &'static str,
    basis: &'static str,
    stale: &'static str,
}

/// Lean `CurrentInput.noticeView`.
fn view(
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
    let (action, basis) = if superseded {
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
    }
}

/// Lean `CurrentInput.showsAnswer`.
fn shows_answer(delegated: bool, completed: bool) -> bool {
    delegated && completed
}

/// A notice's provider text, from its publication alone: every turn after the
/// one it was published in sends these same bytes.
pub(super) fn render(notice: &CompletionNotice, publication: &Message) -> Result<Message> {
    let meta = &notice.metadata;
    let mut evidence = json!({
        "event": notice.key,
        "tool_call_doc_id": notice.tool_call_doc_id,
        "reason": meta.reason,
    });
    let result = if shows_answer(
        meta.tool_name == AGENT_TOOL_NAME,
        meta.status == "completed",
    ) {
        let text = publication
            .rag_text()
            .context("completion notice has no text")?;
        let answer = meta
            .result_text(&text)
            .context("completion notice has invalid result boundaries")?;
        let (answer, truncated) = provider_answer(&answer, NOTIFICATION_SUMMARY_BYTES);
        evidence["answer"] = json!(answer);
        if notice.truncated || truncated {
            "truncated"
        } else {
            "summary"
        }
    } else {
        "omitted"
    };
    evidence["result"] = json!(result);
    Ok(Message::user(meta.provider_notice(&evidence)))
}

pub(in crate::runtime::agent::daemon) fn project_history(
    rows: &mut [SequencedMessage],
) -> Result<()> {
    for row in rows {
        if let Some(notice) = row.completion_notice.as_ref() {
            row.message = render(notice, &row.message)?;
        }
    }
    Ok(())
}

/// What a wake's own context says about the notices it answers, as of its
/// claim.
pub(super) async fn status_section(
    access: &ConfigAccess,
    request: &AgentRequest,
    current: &[CurrentNotice],
) -> Option<String> {
    let mut lines = Vec::with_capacity(current.len());
    for notice in current.iter().filter_map(|row| row.notice.as_ref()) {
        lines.push(status(access, request, notice).await.to_string());
    }
    (!lines.is_empty()).then(|| {
        format!(
            "<background-results>\n{FRAMING}\n{}\n</background-results>",
            lines.join("\n")
        )
    })
}

const FRAMING: &str = "State of the background execution results this turn answers. Their status describes a turn/tool result, not assignment completion.";

async fn status(
    access: &ConfigAccess,
    request: &AgentRequest,
    notice: &CompletionNotice,
) -> serde_json::Value {
    let meta = &notice.metadata;
    let delegated = meta.tool_name == AGENT_TOOL_NAME;
    let mut assignment = "unknown";
    let mut recovery = None;
    let mut superseded = false;
    let mut evidence = json!({
        "event": notice.key,
        "tool_call_id": meta.tool_call_id,
    });
    if delegated {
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
    evidence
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

#[cfg(test)]
#[path = "notice_tests.rs"]
mod tests;
