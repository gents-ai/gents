use crate::client_runtime::ClientRuntime;
use anyhow::{bail, Context, Result};
use gents_protocol::operations::request::{MessageSendBody, MessageSendInput, MessageSendRoute};

use super::super::types::{ChatSendRequest, ChatSendResult, SessionRenameRequest};

pub async fn session_file_inventory(
    core: &ClientRuntime,
    node_did: String,
    session_id: String,
    action: gents_protocol::file_inventory::FileInventoryReadAction,
) -> Result<Option<gents_protocol::file_inventory::FileInventoryObservation>> {
    core.session_file_inventory(&node_did, &session_id, action)
        .await
}

pub async fn tool_file_changes(
    core: &ClientRuntime,
    node_did: String,
    session_id: String,
    request_id: String,
    tool_call_doc_id: String,
    retry_id: Option<String>,
) -> Result<Option<gents_protocol::file_changes::ToolFileChanges>> {
    core.tool_file_changes(
        &node_did,
        &session_id,
        &request_id,
        &tool_call_doc_id,
        retry_id.as_deref(),
    )
    .await
}

pub async fn inventory_file_change(
    core: &ClientRuntime,
    node_did: String,
    session_id: String,
    reference: gents_protocol::file_inventory::FileInventoryImageReference,
    retry_id: Option<String>,
) -> Result<Option<gents_protocol::file_inventory::FileInventoryImage>> {
    core.inventory_file_change(&node_did, &session_id, &reference, retry_id.as_deref())
        .await
}

pub async fn request_output(
    core: &ClientRuntime,
    node_did: String,
    session_id: String,
    request_id: String,
) -> Result<crate::types::RequestOutputView> {
    let output = request_output_state(
        core.request_output(&node_did, &session_id, &request_id)
            .await?,
    );
    Ok(crate::types::RequestOutputView {
        node_did,
        session_id,
        request_id,
        output,
    })
}

fn request_output_state(
    output: Option<gents_session::session::CanonicalRequestOutput>,
) -> crate::types::RequestOutputStateView {
    use crate::types::RequestOutputStateView as View;
    use gents_session::session::CanonicalRequestOutput as Output;
    match output {
        Some(Output::TerminalMessage { presentation, .. }) => View::TerminalMessage { content: presentation.body_markdown },
        Some(Output::TerminalNoMessage) => View::TerminalNoMessage,
        Some(Output::Denied) => View::Unavailable { reason: "Access to this request's canonical answer was denied.".into() },
        Some(Output::RetainedPartial(_)) => View::Unavailable { reason: "This turn ended without a complete reply. Read its transcript before starting another voice turn.".into() },
        Some(Output::Conflicted | Output::Invalid | Output::Retracted) => View::Unavailable { reason: "This request's canonical answer cannot be presented. Check its transcript and runtime status.".into() },
        None | Some(Output::Absent | Output::Live(_) | Output::Settling(_) | Output::Loading | Output::Published { .. }) => View::Loading,
    }
}

pub async fn send_chat_message(
    core: &ClientRuntime,
    request: ChatSendRequest,
) -> Result<ChatSendResult> {
    let node_did = request.node_did.trim().to_string();
    if node_did.is_empty() {
        bail!("node_did is required");
    }
    if let Some(client_did) = request.client_did.as_deref() {
        anyhow::ensure!(
            client_did == core.node_identity().did(),
            "this message was written under another client identity"
        );
    }
    let question_id = request
        .question_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let session_id = request
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    if request.answer.is_some() && session_id.is_none() {
        bail!("a session id is required to send an answer");
    }
    let route = MessageSendRoute {
        node_did: node_did.clone(),
        session_id: session_id.clone(),
        request_id: request.request_id.clone(),
    };
    let ordinary_replay =
        (request.answer.is_none() && question_id.is_none()).then(|| MessageSendInput {
            node_did: node_did.clone(),
            session_id: session_id.clone(),
            request_id: request.request_id.clone(),
            agent_did: request.agent_did.clone(),
            content: request.content.trim().to_string(),
            input: gents_protocol::request_input::RequestInput {
                cwd: request
                    .cwd
                    .as_deref()
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_owned),
                captured_context: request.captured_context.clone().unwrap_or_default(),
                attachments: request.attachments.clone().unwrap_or_default(),
                ..Default::default()
            },
            delivery: request.delivery.into(),
            valid_until: None,
        });
    let checked = core
        .send_message_with_replay_binding(
            route,
            ordinary_replay,
            chat_body(
                core,
                &request,
                &node_did,
                question_id,
                session_id.as_deref(),
            ),
        )
        .await;
    match checked {
        Ok(submitted) => Ok(submitted.into()),
        Err(error) => {
            if let Some(saved) = crate::client_runtime::SavedForDelivery::in_error(error.as_ref()) {
                Ok(ChatSendResult {
                    publication: crate::types::ChatPublication::Retained,
                    node_did: saved.node_did.clone(),
                    session_id: saved.session_id.clone(),
                    request_id: saved.submission_id.clone(),
                    agent_did: saved.agent_did.clone(),
                })
            } else {
                Err(error)
            }
        }
    }
}

async fn chat_body(
    core: &ClientRuntime,
    request: &ChatSendRequest,
    node_did: &str,
    question_id: Option<&str>,
    session_id: Option<&str>,
) -> Result<MessageSendBody> {
    let captured_context = request.captured_context.clone().unwrap_or_default();
    let attachments = request.attachments.clone().unwrap_or_default();
    let (content, question_reply, asking_agent) = match &request.answer {
        Some(answer) => {
            if !request.content.trim().is_empty()
                || !captured_context.is_empty()
                || !attachments.is_empty()
            {
                bail!("an answer renders its own content; send empty content");
            }
            let prepared = super::question::prepare_question_reply(
                core,
                node_did,
                question_id,
                session_id,
                request.agent_did.as_deref(),
                answer,
            )
            .await?;
            (
                prepared.content,
                Some(prepared.question_reply),
                Some(prepared.agent_did),
            )
        }
        None => {
            if question_id.is_some() {
                bail!("answering a question requires an answer");
            }
            (request.content.trim().to_string(), None, None)
        }
    };
    Ok(MessageSendBody {
        agent_did: asking_agent.or_else(|| request.agent_did.clone()),
        content,
        input: gents_protocol::request_input::RequestInput {
            question_reply,
            cwd: chat_folder(core, node_did, request.cwd.as_deref())?,
            captured_context,
            attachments,
            ..Default::default()
        },
        delivery: request.delivery.into(),
        valid_until: None,
    })
}

pub async fn retry_request(
    core: &ClientRuntime,
    request_id: &str,
    node_did: &str,
) -> Result<ChatSendResult> {
    let parent = core.request_in_scope(request_id, node_did)?;
    Ok(core.retry_request(&parent).await?.into())
}

pub(super) fn chat_folder(
    core: &ClientRuntime,
    node_did: &str,
    raw: Option<&str>,
) -> Result<Option<String>> {
    let Some(raw) = raw.map(str::trim).filter(|value| !value.is_empty()) else {
        return Ok(None);
    };
    if core
        .runtime_connections()
        .iter()
        .any(|record| record.node_did == node_did && record.local_node_home.is_some())
    {
        let path = std::path::Path::new(raw);
        if !path.is_absolute() || !path.is_dir() {
            bail!("The chat folder must be an existing folder on this computer.");
        }
    }
    Ok(Some(raw.to_string()))
}

pub async fn fork_session_before_message(
    core: &ClientRuntime,
    request: crate::types::SessionForkBeforeRequest,
) -> Result<crate::types::SessionForkResult> {
    let outcome = core
        .fork_session_before_message(
            &request.node_did,
            &request.session_id,
            &request.message_key,
            &request.client_did,
            &request.child_session_id,
        )
        .await?;
    Ok(crate::types::SessionForkResult {
        node_did: request.node_did.trim().to_owned(),
        session_id: outcome,
    })
}

#[cfg(test)]
mod edit_fork_tests {
    #[test]
    fn fork_wire_requires_the_retained_client_and_destination() {
        let mut request = serde_json::json!({ "nodeDid": "node", "sessionId": "source", "messageKey": "canonical-message" });
        assert!(
            serde_json::from_value::<crate::types::SessionForkBeforeRequest>(request.clone())
                .is_err()
        );
        request["clientDid"] = "client".into();
        assert!(
            serde_json::from_value::<crate::types::SessionForkBeforeRequest>(request.clone())
                .is_err()
        );
        request["childSessionId"] = "child".into();
        let decoded =
            serde_json::from_value::<crate::types::SessionForkBeforeRequest>(request).unwrap();
        assert_eq!(decoded.child_session_id, "child");
        assert_eq!(decoded.client_did, "client");
    }
}

pub async fn set_session_archived(
    core: &ClientRuntime,
    request: crate::types::SessionArchiveRequest,
) -> Result<gents_protocol::session::SessionArchiveReceipt> {
    let revision: u64 = request
        .expected_revision
        .parse()
        .context("expectedRevision must be a canonical nonnegative decimal integer")?;
    anyhow::ensure!(
        revision.to_string() == request.expected_revision,
        "expectedRevision must be a canonical nonnegative decimal integer"
    );
    core.set_session_archived(
        request.node_did.trim(),
        request.session_id.trim(),
        revision,
        request.archived,
    )
    .await
}

pub async fn rename_session(core: &ClientRuntime, request: SessionRenameRequest) -> Result<()> {
    let node_did = request.node_did.trim().to_string();
    if node_did.is_empty() {
        bail!("node_did is required");
    }
    core.rename_session(&node_did, request.session_id.trim(), &request.title)
        .await
}

pub async fn edit_pending_queue(
    core: &ClientRuntime,
    request: super::super::types::PendingQueueEditRequest,
) -> Result<super::super::types::PendingQueueEditResult> {
    let result = core
        .edit_pending_queue(
            &request.node_did,
            &request.session_id,
            gents_session::request::lifecycle::PendingQueueEdit {
                expected_request_doc_ids: request.expected_request_doc_ids,
                selected_request_doc_ids: request.selected_request_doc_ids,
                messages: request
                    .messages
                    .into_iter()
                    .map(
                        |message| gents_session::request::lifecycle::PendingMessageEdit {
                            authored_input: message.authored_input,
                            request_doc_id: message.request_doc_id,
                            content: message.content,
                        },
                    )
                    .collect(),
            },
        )
        .await?;
    Ok(super::super::types::PendingQueueEditResult {
        request_doc_ids: result.request_doc_ids,
        request_ids: result.request_ids,
    })
}

pub async fn steer_pending_message(
    core: &ClientRuntime,
    request: super::super::types::PendingMessageSteerRequest,
) -> Result<super::super::types::PendingQueueEditResult> {
    let result = core
        .steer_pending_message(
            &request.node_did,
            &request.session_id,
            request.expected_request_doc_ids,
            &request.request_doc_id,
            request.request_id.as_deref(),
            request.expected_turn_doc_id.as_deref(),
        )
        .await?;
    Ok(super::super::types::PendingQueueEditResult {
        request_doc_ids: result.request_doc_ids,
        request_ids: result.request_ids,
    })
}

#[cfg(test)]
mod tests {
    use super::request_output_state;

    #[test]
    fn terminal_diagnostic_history_cannot_keep_voice_waiting_for_a_complete_answer() {
        let state = request_output_state(Some(
            gents_session::session::CanonicalRequestOutput::RetainedPartial(Vec::new()),
        ));
        assert!(matches!(
            state,
            crate::types::RequestOutputStateView::Unavailable { .. }
        ));
        assert!(matches!(
            request_output_state(None),
            crate::types::RequestOutputStateView::Loading
        ));
    }
}
