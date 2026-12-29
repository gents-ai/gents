use anyhow::{Context, Result};
use chrono::Utc;
use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessControlScope {
    pub request_id: String,
    pub session_id: String,
    pub node_did: String,
    pub requester_did: Option<String>,
}

impl ProcessControlScope {
    pub fn authorizes(
        &self,
        owner_session_id: &str,
        owner_node_did: &str,
        owner_requester_did: Option<&str>,
    ) -> bool {
        self.session_id == owner_session_id
            && self.node_did == owner_node_did
            && self.requester_did.as_deref() == owner_requester_did
    }
}

#[derive(Debug, Deserialize)]
struct BackgroundedRow {
    lifecycle_state: String,
    spawned_by_tool_call_doc_id: Option<String>,
}

/// A pending spawned child is a durable admission reservation created in the
/// same transaction as its slot check; pending provider calls are not admitted.
pub fn decode_live_backgrounded_rows(value: serde_json::Value) -> anyhow::Result<usize> {
    let rows: Vec<BackgroundedRow> =
        serde_json::from_value(value).context("decode background row count")?;
    Ok(rows
        .into_iter()
        .filter(|row| row.lifecycle_state == "running" || row.spawned_by_tool_call_doc_id.is_some())
        .count())
}

/// The caller request's backgrounded tool rows that have not ended, read
/// through `reader` so an adoption counts them inside its transaction.
pub async fn count_live_backgrounded_rows_in<R>(
    reader: &R,
    request_doc_id: &str,
) -> anyhow::Result<usize>
where
    R: gents_store::config_client::ConfigRead,
{
    let escaped_request_doc_id = gents_store::graphql::escape_graphql_string(request_doc_id);
    let request = reader
        .execute_read(&format!(
            r#"{{ AgentRequest(docID: "{escaped_request_doc_id}") {{ {} }} }}"#,
            gents_protocol::session::FILED_UNDER_ID
        ))
        .await?;
    let filed_under = request
        .pointer("/data/AgentRequest/0")
        .and_then(|row| row[gents_protocol::session::FILED_UNDER_ID].as_str())
        .with_context(|| format!("request document {request_doc_id} names no filed session"))?;
    let filed_under = gents_store::graphql::escape_graphql_string(filed_under);
    let nonterminal = gents_protocol::tool_call::ToolCallState::nonterminal_graphql_list();
    let query = format!(
        r#"{{
            AgentToolCall(
                filter: {{
                    request_doc_id: {{ _eq: "{escaped_request_doc_id}" }},
                    _filed_underID: {{ _eq: "{filed_under}" }},
                    await_mode: {{ _eq: "background" }},
                    lifecycle_state: {{ _in: {nonterminal} }}
                }}
            ) {{
                lifecycle_state spawned_by_tool_call_doc_id
            }}
        }}"#
    );
    let response = reader.execute_read(&query).await.map_err(|error| {
        anyhow::Error::from(error).context(format!(
            "query live backgrounded tool count for request document {request_doc_id} failed"
        ))
    })?;
    let value = response
        .pointer("/data/AgentToolCall")
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("background row count omitted AgentToolCall rows"))?;
    decode_live_backgrounded_rows(value)
}

pub fn supports_foreground_backgrounding(name: &str) -> bool {
    name == gents_protocol::tool_names::BASH_TOOL_NAME
}

/// Requests a handoff of one exact native invocation. The runtime publishes
/// its background receipt only after assuming responsibility for completion.
/// The count here is checked against the host ceiling because the caller has
/// no Agent configuration; the runtime checks the Agent's Tools
/// `host.max_background_tool_calls` when it adopts the handoff.
pub async fn request_foreground_backgrounding(
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_id: &str,
    tool_call_id: &str,
) -> Result<bool> {
    use gents_protocol::document_query::{
        fields::agent_tool_call as fields, filed_under_session, Filter, Input, Query, Selection,
        Update,
    };
    let lookup = Query::select(
        Selection::doc_id()
            .field(fields::REQUEST_DOC_ID)
            .field(fields::TOOL_NAME)
            .field(fields::LIFECYCLE_STATE)
            .field(fields::AWAIT_MODE)
            .field(fields::PLUGIN_PARENT_TOOL_CALL_DOC_ID)
            .field(fields::BACKGROUND_REQUESTED_AT)
            .field(fields::STARTED_AT)
            .field(fields::DEADLINE_AT),
    )
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .filter(Filter::eq(fields::SESSION_ID, session_id))
    .filter(filed_under_session(node_did, session_id))
    .filter(Filter::eq(fields::REQUEST_ID, request_id))
    .filter(Filter::eq(fields::TOOL_CALL_ID, tool_call_id))
    .limit(2)
    .render();
    let response = access.read(&lookup).await?;
    let rows = response
        .pointer("/data/AgentToolCall")
        .and_then(serde_json::Value::as_array)
        .context("background request lookup omitted tool rows")?;
    anyhow::ensure!(
        rows.len() == 1,
        "background request requires one exact tool invocation"
    );
    let row = &rows[0];
    anyhow::ensure!(
        row["tool_name"]
            .as_str()
            .is_some_and(supports_foreground_backgrounding)
            && row["plugin_parent_tool_call_doc_id"].is_null(),
        "only a direct native Bash command can be backgrounded"
    );
    if row["lifecycle_state"].as_str() != Some("running") {
        return Ok(false);
    }
    if row["await_mode"].as_str() == Some("background") || !row["background_requested_at"].is_null()
    {
        return Ok(true);
    }
    anyhow::ensure!(
        count_live_backgrounded_rows_in(
            access,
            row["request_doc_id"]
                .as_str()
                .context("background request missing request document identity")?,
        )
        .await?
            < gents_protocol::job::MAX_BACKGROUNDED_TOOLS_PER_PARENT,
        "background process limit reached; wait for a background process to finish"
    );
    let doc = row["_docID"]
        .as_str()
        .context("tool missing physical identity")?;
    let started = row["started_at"]
        .as_str()
        .context("tool missing start time")?;
    let deadline = row["deadline_at"]
        .as_str()
        .context("tool missing deadline")?;
    let now = Utc::now().to_rfc3339();
    let update = Update::doc(
        doc,
        Input::new()
            .set(fields::BACKGROUND_REQUESTED_AT, &now)
            .set(fields::STARTED_AT, started)
            .set(fields::DEADLINE_AT, deadline),
    )
    .filter(Filter::eq(fields::DOC_ID, doc))
    .filter(Filter::eq(fields::NODE_DID, node_did))
    .filter(Filter::eq(fields::SESSION_ID, session_id))
    .filter(filed_under_session(node_did, session_id))
    .filter(Filter::eq(fields::REQUEST_ID, request_id))
    .filter(Filter::eq(fields::TOOL_CALL_ID, tool_call_id))
    .filter(Filter::eq(fields::LIFECYCLE_STATE, "running"))
    .filter(Filter::eq(fields::AWAIT_MODE, "foreground"))
    .render();
    let result = access
        .write_rendered("tool.request_background", &update)
        .await?;
    Ok(result
        .pointer("/data/update_AgentToolCall")
        .and_then(serde_json::Value::as_array)
        .is_some_and(|rows| !rows.is_empty()))
}
