use super::*;

pub async fn drain_all_pending_session_requests_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    reason: &str,
) -> Result<Vec<String>> {
    drain_pending_session_requests_where_in_txn(
        txn,
        session_id,
        node_did,
        requester_did,
        reason,
        is_any_pending_request,
    )
    .await
}

fn is_any_pending_request(_: &AgentRequestRow) -> bool {
    true
}

// SAFETY: `node_did` scopes both the pending-row scan and mutation.
async fn drain_pending_session_requests_where_in_txn(
    txn: &ConfigApplyTxn<'_>,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    reason: &str,
    should_drain: fn(&AgentRequestRow) -> bool,
) -> Result<Vec<String>> {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let response = {
        use gents_protocol::document_query::{
            fields::agent_request as fields, session_scope, Filter, Query, Selection,
        };
        let rendered = Query::select(
            Selection::doc_id()
                .field(fields::REQUEST_ID)
                .field(fields::LIFECYCLE_STATE)
                .field(fields::EXECUTION_ORIGIN)
                .field(fields::INPUT),
        )
        .filter(session_scope(node_did, session_id, requester_did))
        .filter(Filter::any_of(
            fields::LIFECYCLE_STATE,
            [
                RequestLifecycleState::WorkspaceBindingPending,
                RequestLifecycleState::Pending,
            ]
            .map(RequestLifecycleState::as_str),
        ))
        .render();
        txn.run(&rendered).await?
    };
    let pending = &response["data"]["AgentRequest"];
    anyhow::ensure!(
        pending.is_array(),
        "pending AgentRequest query omitted rows"
    );
    let rows: Vec<AgentRequestRow> = serde_json::from_value(pending.clone())?;

    let mut drained = Vec::new();
    for row in rows.into_iter().filter(should_drain) {
        let transition = row
            .lifecycle_state
            .context("pending AgentRequest row is missing its lifecycle state")?
            .transition_to(RequestLifecycleState::Interrupted)?;
        let terminalized_at = chrono::Utc::now().to_rfc3339();
        let doc_id = row
            .doc_id
            .as_deref()
            .context("pending AgentRequest row is missing _docID")?;
        let escaped_doc_id = escape_graphql_string(doc_id);
        let mutation = format!(
            r#"mutation($input: AgentRequestMutationInputArg!) {{
                update_AgentRequest(
                    filter: {{
                        _docID: {{ _eq: "{escaped_doc_id}" }},
                        {scope},
                        lifecycle_state: {{ _eq: "{pending}" }}
                    }},
                    input: $input
                ) {{ _docID request_id workspace_id workspace_owner_node_did }}
            }}"#,
            pending = transition.from().as_str(),
        );
        let response = txn
            .execute_client_signed_update(
                &mutation,
                &serde_json::json!({"input": {
                    "lifecycle_state": transition.to().as_str(),
                    "failure_reason": reason,
                    "terminalized_at": terminalized_at,
                    "terminal_redrive_attempts": 0,
                    "terminal_output": gents_protocol::output::TerminalOutput::NoMessage,
                }}),
                gents_protocol::schemas::AGENT_REQUEST,
            )
            .await?;
        let updated = response["data"]
            .get("update_AgentRequest")
            .context("pending AgentRequest drain mutation omitted affected rows")?;
        let affected = match updated {
            Value::Null => None,
            Value::Array(rows) if rows.is_empty() => None,
            Value::Array(rows) if rows.len() == 1 => Some(&rows[0]),
            Value::Object(_) => Some(updated),
            _ => anyhow::bail!("pending AgentRequest drain mutation returned unexpected rows"),
        };
        if let Some(affected) = affected {
            anyhow::ensure!(
                affected["_docID"].as_str() == Some(doc_id),
                "pending AgentRequest drain mutation updated another physical request"
            );
            crate::request::workspace_binding::release_terminal_writer_binding(txn, affected)
                .await?;
            crate::request::hooks::points::request_terminal(
                txn,
                node_did,
                doc_id,
                &row.request_id,
                RequestLifecycleState::Interrupted,
                reason,
                &terminalized_at,
            )
            .await?;
            drained.push(row.request_id);
        }
    }

    Ok(drained)
}
