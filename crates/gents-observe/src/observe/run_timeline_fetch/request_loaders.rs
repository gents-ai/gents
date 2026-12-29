use super::query_helpers::query_rows;
use super::*;
use gents_protocol::row::AgentRequestRow;

const TIMELINE_REQUEST_FIELDS: &str =
    "_docID request_id node_did requester_did agent_did session_id content max_total_tokens \
    input lifecycle_state backend_id failure_reason created_at retry_count \
    interrupt_generation caused_by_trigger_id caused_by_trigger_kind caused_by_correlation \
    caused_by_trigger_context caused_by_source_doc_id caused_by_parent_request_id \
    caused_by_parent_request_doc_id caused_by_parent_tool_call_id \
    caused_by_parent_tool_call_doc_id workspace_id workspace_authority \
    workspace_owner_node_did workspace_seal_hash execution_origin";

/// Requests of [`load_request_rows`] that `query` selects by an identifier
/// alone, with their filed session: one filed under a session its text does
/// not name is left out before decoding.
async fn load_filed_request_rows(
    access: &ConfigAccess,
    query: &str,
) -> Result<Vec<TimelineRequestRow>> {
    let mut rows = query_rows(access, "AgentRequest", query).await?;
    rows.retain(gents_protocol::session::filed_under_named_session);
    rows.into_iter()
        .map(|row| {
            serde_json::from_value::<AgentRequestRow>(row)
                .map(TimelineRequestRow::from)
                .context("decoding AgentRequest row")
        })
        .collect()
}

async fn load_request_rows(access: &ConfigAccess, query: &str) -> Result<Vec<TimelineRequestRow>> {
    Ok(load_rows::<AgentRequestRow>(access, "AgentRequest", query)
        .await?
        .into_iter()
        .map(TimelineRequestRow::from)
        .collect())
}

/// How a timeline's root request is named.
#[derive(Clone, Copy)]
pub(super) enum RootRequest<'a> {
    Id(&'a str),
    IdInSession(&'a str, &'a str),
    Document(&'a str),
}

pub async fn load_timeline_request_by_id(
    access: &ConfigAccess,
    request_id: &str,
    session_id: Option<&str>,
) -> Result<TimelineRequestRow> {
    let root = match session_id {
        Some(session_id) => RootRequest::IdInSession(request_id, session_id),
        None => RootRequest::Id(request_id),
    };
    load_timeline_root_request(access, root).await
}

pub(super) async fn load_timeline_root_request(
    access: &ConfigAccess,
    root: RootRequest<'_>,
) -> Result<TimelineRequestRow> {
    let name = match root {
        RootRequest::Id(name) | RootRequest::IdInSession(name, _) | RootRequest::Document(name) => {
            name
        }
    };
    let escaped = escape_graphql_string(name);
    let query = match root {
        RootRequest::Id(_) => format!(
            r#"{{ AgentRequest(filter: {{ purpose: {{ _eq: "normal" }}, request_id: {{ _eq: "{escaped}" }} }}, order: {{ created_at: DESC }}) {{ filed_under {{ node_did session_id }} {TIMELINE_REQUEST_FIELDS} }} }}"#
        ),
        RootRequest::IdInSession(_, session_id) => {
            return the_named_request(
                name,
                load_requests_in_session(access, name, session_id).await?,
            )
        }
        RootRequest::Document(_) => format!(
            r#"{{ AgentRequest(filter: {{ purpose: {{ _eq: "normal" }}, _docID: {{ _eq: "{escaped}" }} }}) {{ filed_under {{ node_did session_id }} {TIMELINE_REQUEST_FIELDS} }} }}"#
        ),
    };
    the_named_request(name, load_filed_request_rows(access, &query).await?)
}

/// The requests `request_id` names in the session `session_id`, of whichever
/// Node: the session says which Node its requests name.
async fn load_requests_in_session(
    access: &ConfigAccess,
    request_id: &str,
    session_id: &str,
) -> Result<Vec<TimelineRequestRow>> {
    let session = escape_graphql_string(session_id);
    let sessions = query_rows(
        access,
        "AgentSession",
        &format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ node_did }} }}"#
        ),
    )
    .await?;
    let request = escape_graphql_string(request_id);
    let mut rows = Vec::new();
    for node_did in sessions
        .iter()
        .filter_map(|session| session["node_did"].as_str())
        .collect::<std::collections::BTreeSet<_>>()
    {
        let filed = gents_protocol::session::filed_under_filter(node_did, session_id);
        let node = escape_graphql_string(node_did);
        rows.extend(
            load_request_rows(
                access,
                &format!(
                    r#"{{ AgentRequest(filter: {{ {filed}, node_did: {{ _eq: "{node}" }}, session_id: {{ _eq: "{session}" }}, purpose: {{ _eq: "normal" }}, request_id: {{ _eq: "{request}" }} }}, order: {{ created_at: DESC }}, limit: 2) {{ {TIMELINE_REQUEST_FIELDS} }} }}"#
                ),
            )
            .await?,
        );
    }
    Ok(rows)
}

fn the_named_request(name: &str, mut rows: Vec<TimelineRequestRow>) -> Result<TimelineRequestRow> {
    match rows.len() {
        0 => Err(anyhow::anyhow!("request {name} not found")),
        1 => Ok(rows.remove(0)),
        count => anyhow::bail!(
            "request_id {name} names a request in {count} sessions; select one by its session ID"
        ),
    }
}

pub(super) async fn load_timeline_requests_for_session(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
) -> Result<Vec<TimelineRequestRow>> {
    let scope =
        gents_protocol::session::filed_session_scope_filter(node_did, session_id, requester_did);
    let query = format!(
        r#"{{
            AgentRequest(
                filter: {{ {scope}, purpose: {{ _eq: "normal" }} }},
                order: {{ created_at: ASC }}
            ) {{
                {TIMELINE_REQUEST_FIELDS}
            }}
        }}"#,
    );
    load_request_rows(access, &query).await
}

pub(super) async fn load_timeline_child_requests(
    access: &ConfigAccess,
    parent_request_doc_id: &str,
) -> Result<Vec<TimelineRequestRow>> {
    let query = format!(
        r#"{{
            AgentRequest(
                filter: {{ purpose: {{ _eq: "normal" }}, caused_by_parent_request_doc_id: {{ _eq: "{}" }} }},
                order: {{ created_at: ASC }}
            ) {{
                filed_under {{ node_did session_id }}
                {TIMELINE_REQUEST_FIELDS}
            }}
        }}"#,
        escape_graphql_string(parent_request_doc_id)
    );
    load_filed_request_rows(access, &query).await
}
