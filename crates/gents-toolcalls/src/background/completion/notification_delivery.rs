use super::*;
use gents_protocol::background_completion::{
    background_completion_notification_message_key, owes_completion_delivery, CompletionDelivery,
    BACKGROUND_COMPLETION_WAKE_PROMPT,
};
use gents_protocol::rendering::{
    replay_tool_completion_presentation, tool_completion_presentation,
};
use gents_protocol::tool_call::ToolCallState;
use gents_session::request::lifecycle::queue::BackgroundCompletionNotification;

pub(super) struct SideEffects {
    pub(super) wake_request_id: Option<String>,
    pub(super) created_wake: bool,
    pub(super) settled_without_wake_reason: Option<String>,
}

/// A background tool call's completion as its parent request is told: the
/// parent session and request, the tool call row and name, its status,
/// result and reason, and how the notice wakes the parent.
pub struct BackgroundToolCompletion<'a> {
    pub parent_session_id: &'a str,
    pub parent_request_id: &'a str,
    pub tool_call_doc_id: &'a str,
    pub tool_name: &'a str,
    pub status: &'a str,
    pub result: &'a str,
    pub reason: Option<&'a str>,
    pub wake: gents_protocol::request_lifecycle::RequestHopCause,
}

pub async fn append_background_tool_completion(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    completion: &BackgroundToolCompletion<'_>,
) -> Result<()> {
    let parent_request_id = completion.parent_request_id;
    let parent_request =
        gents_session::request::binding::load_agent_request_with_access(access, parent_request_id)
            .await?
            .ok_or_else(|| anyhow!("parent AgentRequest {parent_request_id} not found"))?;

    append_with_parent(node, access, &parent_request, completion).await
}

pub(crate) async fn append_background_tool_completion_for_parent(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    parent_request_doc_id: &str,
    completion: &BackgroundToolCompletion<'_>,
) -> Result<()> {
    let parent_request = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        access,
        parent_request_doc_id,
    )
    .await?
    .ok_or_else(|| anyhow!("parent AgentRequest {parent_request_doc_id} not found"))?;
    append_with_parent(node, access, &parent_request, completion).await
}

async fn append_with_parent(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    parent_request: &gents_protocol::row::AgentRequest,
    completion: &BackgroundToolCompletion<'_>,
) -> Result<()> {
    let BackgroundToolCompletion {
        parent_session_id,
        parent_request_id,
        tool_call_doc_id,
        tool_name,
        status,
        result,
        reason,
        wake,
    } = *completion;
    anyhow::ensure!(
        parent_request.request_id == parent_request_id,
        "background completion parent request mismatch"
    );
    anyhow::ensure!(
        access.actor_did().as_deref() == Some(parent_request.agent_did.as_str()),
        "background completion actor mismatch"
    );
    anyhow::ensure!(
        parent_request.session_id == parent_session_id,
        "background completion parent session mismatch"
    );
    let existing =
        existing_tool_completion_notification(access, parent_request, tool_call_doc_id).await?;
    let tool_call_id = load_tool_call_id(access, tool_call_doc_id).await?;
    let key = background_completion_notification_message_key(tool_call_doc_id, "tool");
    let (notification, presentation) = match &existing {
        Some(existing) => {
            let stored = stored_notification_text(access, parent_request, &existing.doc_id).await?;
            replay_tool_completion_presentation(
                &tool_call_id,
                tool_name,
                status,
                result,
                reason,
                &stored,
            )
            .ok_or_else(|| {
                gents_session::request::streaming::canonical::MessageKeyConflict::new(
                    &key,
                    "published background notification differs from the completion",
                )
            })?
        }
        None => {
            let budget = gents_tools::surface::configured_output_budget(
                node,
                &parent_request.node_did,
                &parent_request.agent_did,
                tool_name,
            )
            .await
            .min(gents_protocol::rendering::NOTIFICATION_SUMMARY_BYTES);
            tool_completion_presentation(&tool_call_id, tool_name, status, result, reason, budget)
        }
    };
    let effects = ensure_notification_delivery(
        node,
        access,
        parent_request,
        existing,
        wake,
        NotificationDelivery {
            content: &notification,
            message_key: &key,
            native: gents_session::request::lifecycle::queue::ToolNotificationPublication {
                tool_call_doc_id: tool_call_doc_id.to_owned(),
                presentation,
            },
        },
    )
    .await?;
    mark_background_tool_notification_delivered(
        access,
        &parent_request.node_did,
        parent_request_id,
        tool_call_doc_id,
    )
    .await?;
    mark_background_tool_completion_side_effects_done(
        access,
        tool_call_doc_id,
        effects.settled_without_wake_reason.as_deref(),
    )
    .await?;
    tracing::debug!(
        parent_session_id, parent_request_id, tool_call_doc_id,
        wake_request_id = ?effects.wake_request_id,
        created_wake = effects.created_wake,
        settled_without_wake_reason = ?effects.settled_without_wake_reason,
        "persisted background completion side effects"
    );
    Ok(())
}

async fn stored_notification_text(
    access: &gents_store::config_client::ConfigAccess,
    parent: &gents_protocol::row::AgentRequest,
    notification_doc_id: &str,
) -> Result<String> {
    let (_, message) = gents_session::session::load_canonical_message(
        access,
        notification_doc_id,
        &parent.node_did,
        parent.requester_did.as_deref(),
    )
    .await
    .with_context(|| format!("reading published background notification {notification_doc_id}"))?;
    message
        .rag_text()
        .context("published background notification has no text")
}

async fn load_tool_call_id(
    access: &gents_store::config_client::ConfigAccess,
    tool_call_doc_id: &str,
) -> Result<String> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, Filter, Query, Selection,
    };
    let query = Query::select(Selection::doc_id().field(fields::TOOL_CALL_ID))
        .filter(Filter::eq(fields::DOC_ID, tool_call_doc_id))
        .limit(2)
        .render();
    let response = access.read(&query).await?;
    let rows: Vec<serde_json::Value> =
        serde_json::from_value(response["data"]["AgentToolCall"].clone())?;
    anyhow::ensure!(
        rows.len() == 1,
        "background tool notification requires one exact physical lifecycle row"
    );
    rows[0]
        .get("tool_call_id")
        .and_then(serde_json::Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(str::to_owned)
        .context("background tool notification lifecycle omitted tool_call_id")
}

struct NotificationDelivery<'a> {
    content: &'a str,
    message_key: &'a str,
    native: gents_session::request::lifecycle::queue::ToolNotificationPublication,
}

async fn ensure_notification_delivery(
    node: &std::sync::Arc<EmbeddedNode>,
    access: &gents_store::config_client::ConfigAccess,
    parent: &gents_protocol::row::AgentRequest,
    existing: Option<side_effects::ExistingNotification>,
    wake: gents_protocol::request_lifecycle::RequestHopCause,
    delivery: NotificationDelivery<'_>,
) -> Result<SideEffects> {
    let enqueued =
        gents_session::request::lifecycle::queue::persist_background_completion_with_message_canonical_with_access(
            access,
            node,
            parent,
            BackgroundCompletionNotification {
                content: delivery.content,
                message_key: delivery.message_key,
                wake_content: BACKGROUND_COMPLETION_WAKE_PROMPT,
                queue: RequestQueue {
                    delivery: Default::default(),
                    position: None,
                    source: QueueSource::BackgroundCompletion,
                    policy: QueuePolicy::Coalesce,
                    key: Some(QueueSource::BackgroundCompletion.queue_key(&parent.session_id)),
                    queued_after_request_id: Some(parent.request_id.clone()),
                    interrupted_request_id: None,
                    background_completion_wake_version: None,
                },
                existing_notification_doc_id: existing
                    .as_ref()
                    .map(|receipt| receipt.doc_id.as_str()),
                wake,
            },
            &delivery.native,
        )
        .await?;
    Ok(SideEffects {
        wake_request_id: enqueued.request.map(|request| request.request_id),
        created_wake: enqueued.created_request,
        settled_without_wake_reason: enqueued.settled_without_wake_reason,
    })
}

async fn mark_background_tool_notification_delivered(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    parent_request_id: &str,
    tool_call_doc_id: &str,
) -> Result<()> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, Filter, Input, Update,
    };
    let delivered_at = Utc::now().to_rfc3339();
    let mutation = Update::matching(
        Filter::eq(fields::NODE_DID, node_did)
            .and(Filter::eq(fields::REQUEST_ID, parent_request_id))
            .and(Filter::eq(fields::DOC_ID, tool_call_doc_id))
            .and(Filter::is_null(
                fields::COMPLETION_NOTIFICATION_DELIVERED_AT,
            )),
        Input::new().set(fields::COMPLETION_NOTIFICATION_DELIVERED_AT, &delivered_at),
    )
    .render();
    access
        .write_rendered("mark_background_tool_notification_delivered", &mutation)
        .await?;
    Ok(())
}

async fn mark_background_tool_completion_side_effects_done(
    access: &gents_store::config_client::ConfigAccess,
    tool_call_doc_id: &str,
    settled_without_wake_reason: Option<&str>,
) -> Result<()> {
    let escaped_doc_id = escape_graphql_string(tool_call_doc_id);
    let settled_reason = settled_without_wake_reason.map(str::to_owned);
    access
        .transact_write("mark_background_completion_side_effects_done", |txn| {
            let escaped_doc_id = &escaped_doc_id;
            let settled_reason = settled_reason.as_deref();
            Box::pin(async move {
                let query = format!(
                    r#"{{ AgentToolCall(docIDs: ["{escaped_doc_id}"]) {{ _docID status lifecycle_state started_at deadline_at completed_at stuck_since }} }}"#
                );
                let response = txn.execute(&query).await?;
                let row = response
                    .get("data")
                    .and_then(|data| data.get("AgentToolCall"))
                    .and_then(serde_json::Value::as_array)
                    .and_then(|rows| rows.first())
                    .ok_or_else(|| {
                        anyhow!("background completion tool row {tool_call_doc_id} not found")
                    })?;
                let doc_id = row
                    .get("_docID")
                    .and_then(serde_json::Value::as_str)
                    .ok_or_else(|| {
                        anyhow!("background completion tool row {tool_call_doc_id} not found")
                    })?;
                let status = row
                    .get("status")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if matches!(
                    CompletionDelivery::parse(status),
                    Some(
                        CompletionDelivery::Delivered
                            | CompletionDelivery::SettledWithoutWake { .. }
                    )
                ) {
                    return Ok(());
                }
                let lifecycle_state = row
                    .get("lifecycle_state")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or_default();
                if !ToolCallState::from_persisted(lifecycle_state)
                    .is_some_and(|state| owes_completion_delivery(state, Some(status)))
                {
                    anyhow::bail!(
                        "background completion tool row {tool_call_doc_id} is not awaiting terminal side effects"
                    );
                }
                let escaped_found_id = escape_graphql_string(doc_id);
                let escaped_status = escape_graphql_string(status);
                let target_status = match settled_reason {
                    Some(reason) => CompletionDelivery::SettledWithoutWake { reason }.render(),
                    None => CompletionDelivery::Delivered.render(),
                };
                let escaped_target = escape_graphql_string(&target_status);
                let mut fields = Vec::new();
                super::datetime_fields::push_datetime_field(
                    &mut fields,
                    &[],
                    "started_at",
                    row.get("started_at").and_then(serde_json::Value::as_str),
                );
                super::datetime_fields::push_datetime_field(
                    &mut fields,
                    &[],
                    "deadline_at",
                    row.get("deadline_at").and_then(serde_json::Value::as_str),
                );
                super::datetime_fields::push_datetime_field(
                    &mut fields,
                    &[],
                    "completed_at",
                    row.get("completed_at").and_then(serde_json::Value::as_str),
                );
                super::datetime_fields::push_datetime_field(
                    &mut fields,
                    &[],
                    "stuck_since",
                    row.get("stuck_since").and_then(serde_json::Value::as_str),
                );
                let datetime_fields = if fields.is_empty() {
                    String::new()
                } else {
                    format!(", {}", fields.join(", "))
                };
                let mutation = format!(
                    r#"mutation {{
                        update_AgentToolCall(
                            docID: "{escaped_found_id}",
                            filter: {{ status: {{ _eq: "{escaped_status}" }} }},
                            input: {{ status: "{escaped_target}"{datetime_fields} }}
                        ) {{ _docID }}
                    }}"#
                );
                txn.execute(&mutation).await?;
                Ok(())
            })
        })
        .await
}
