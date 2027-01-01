use super::*;
use anyhow::Context;
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::ToolCallState;

pub fn sequence_message_key(
    node_did: &str,
    session_id: &str,
    requester_did: Option<&str>,
    sequence: u32,
) -> String {
    format!(
        "message:{}",
        serde_json::to_string(&(node_did, session_id, requester_did, sequence))
            .expect("session scope serializes")
    )
}

#[cfg(feature = "embedded-node")]
pub async fn load_history(
    node: &EmbeddedNode,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Vec<Message>> {
    load_history_through_sequence(node, session_id, node_did, requester_did, None).await
}

#[cfg(any(test, feature = "test-fixtures"))]
pub async fn load_history_with_access(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
) -> Result<Vec<Message>> {
    Ok(super::output::sequenced::load_sequenced_messages_using(
        super::output::access::ReadAccess::Config(access),
        session_id,
        node_did,
        requester_did,
        super::output::sequenced::SequencedMessageFilter::default(),
    )
    .await?
    .into_iter()
    .map(|row| row.message)
    .collect())
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn load_history_through_sequence(
    node: &EmbeddedNode,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    through_sequence: Option<u32>,
) -> Result<Vec<Message>> {
    Ok(load_sequenced_history_projection(
        node,
        session_id,
        node_did,
        requester_did,
        through_sequence,
        None,
        None,
    )
    .await?
    .into_iter()
    .map(|row| row.message)
    .collect())
}

/// The history a request's provider input starts from, in provider order.
/// `after_sequence` is the compaction cursor: rows it covers are left out,
/// except notices that follow rows published after it.
#[cfg(feature = "embedded-node")]
pub async fn load_sequenced_history_for_request(
    node: &std::sync::Arc<EmbeddedNode>,
    request: &gents_protocol::row::AgentRequest,
    through_sequence: Option<u32>,
    after_sequence: Option<u32>,
    provider_profile: gents_loop::provider_input::ProviderInputProfile,
    include_request_input: bool,
) -> Result<Vec<SequencedMessage>> {
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(request.agent_did.clone())?,
    );
    let started = std::time::Instant::now();
    let floor = match after_sequence {
        Some(cursor) => {
            let scope = gents_protocol::session::filed_session_scope_filter(
                &request.node_did,
                &request.session_id,
                request.requester_did.as_deref(),
            );
            super::notice_placement::held_floor(&access, &scope, cursor).await?
        }
        None => None,
    };
    let mut history = super::output::sequenced::load_sequenced_messages_using(
        super::output::access::ReadAccess::Config(&access),
        &request.session_id,
        &request.node_did,
        request.requester_did.as_deref(),
        super::output::sequenced::SequencedMessageFilter {
            through_sequence,
            after_sequence: floor.map_or(after_sequence, |floor| floor.checked_sub(1)),
            exclude_request_doc_id: (!include_request_input).then_some(request.doc_id.as_str()),
            replay_profile: Some(provider_profile),
            output_reads: super::output::sequenced::OutputReads::default(),
        },
    )
    .await?;
    history = super::notice_placement::place_history(&access, &request.doc_id, history).await?;
    if let Some(cursor) = after_sequence {
        history.retain(|row| super::kept_after(row.sequence, row.held.as_ref(), cursor));
    }
    tracing::info!(
        request_doc_id = %request.doc_id,
        elapsed_ms = started.elapsed().as_millis() as u64,
        "loaded active request history"
    );
    Ok(history)
}

#[cfg(feature = "embedded-node")]
pub async fn resumed_request_has_published_input(
    node: &std::sync::Arc<EmbeddedNode>,
    request: &gents_protocol::row::AgentRequest,
) -> Result<bool> {
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(request.agent_did.clone())?,
    );
    let scope = gents_protocol::session::filed_session_scope_filter(
        &request.node_did,
        &request.session_id,
        request.requester_did.as_deref(),
    );
    let key = gents_store::graphql::escape_graphql_string(
        &gents_protocol::output::rows::authored_message_key(&request.doc_id, "prompt"),
    );
    let fields = gents_protocol::output::rows::AGENT_MESSAGE_FIELDS;
    let response = access
        .execute(&format!(r#"{{ AgentMessage(filter: {{ {scope}, message_key: {{ _eq: "{key}" }} }}, limit: 2) {{ {fields} }} }}"#))
        .await?;
    let rows = response
        .pointer("/data/AgentMessage")
        .and_then(serde_json::Value::as_array)
        .context("resumed request input query omitted rows")?;
    anyhow::ensure!(
        rows.len() <= 1,
        "resumed request has ambiguous authored input"
    );
    let Some(row) = rows.first() else {
        return Ok(false);
    };
    let row = gents_protocol::output::rows::decode_transcript_message_row(row)?;
    anyhow::ensure!(
        row.message.session_id == request.session_id
            && row.message.node_did == request.node_did
            && row.message.requester_did == request.requester_did
            && row.message.role == gents_protocol::output::MessageRole::User
            && super::output::sequenced::is_current_admission_input(&row.message, &request.doc_id),
        "resumed request input does not match its admitted scope"
    );
    Ok(true)
}

#[cfg(feature = "embedded-node")]
pub async fn retry_has_published_input(
    node: &std::sync::Arc<EmbeddedNode>,
    request: &gents_protocol::row::AgentRequest,
) -> Result<bool> {
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(request.agent_did.clone())?,
    );
    let Some(mut parent_id) = request.retry_parent_request_doc_id.clone() else {
        return Ok(false);
    };
    let mut visited = rapidhash::RapidHashSet::default();
    loop {
        anyhow::ensure!(
            visited.insert(parent_id.clone()),
            "retry parent chain contains a cycle"
        );
        let rendered = {
            use gents_protocol::document_query::{
                fields::{
                    agent_message as message_fields, agent_request as request_fields,
                    agent_tool_call as tool_call_fields,
                },
                filed_under_session, session_scope, Filter, Query, QuerySet, Selection,
            };
            let key = gents_protocol::output::rows::authored_message_key(&parent_id, "prompt");
            let parent_request = Query::select(
                Selection::doc_id()
                    .field(request_fields::NODE_DID)
                    .field(request_fields::REQUESTER_DID)
                    .field(request_fields::SESSION_ID)
                    .field(request_fields::LIFECYCLE_STATE)
                    .field(request_fields::RETRY_PARENT_REQUEST_DOC_ID),
            )
            .filter(Filter::eq(request_fields::DOC_ID, parent_id.as_str()))
            .limit(2);
            let prompts = Query::select(Selection::doc_id())
                .filter(session_scope(
                    &request.node_did,
                    &request.session_id,
                    request.requester_did.as_deref(),
                ))
                .filter(Filter::eq(message_fields::MESSAGE_KEY, key))
                .limit(2);
            let foreground_tool_calls = Query::select(Selection::doc_id())
                .filter(Filter::eq(
                    tool_call_fields::REQUEST_DOC_ID,
                    parent_id.as_str(),
                ))
                .filter(filed_under_session(&request.node_did, &request.session_id))
                .filter(Filter::any_of(
                    tool_call_fields::LIFECYCLE_STATE,
                    ToolCallState::nonterminal().map(ToolCallState::as_str),
                ))
                .filter(Filter::any([
                    Filter::eq(tool_call_fields::AWAIT_MODE, "foreground"),
                    Filter::is_null(tool_call_fields::AWAIT_MODE),
                ]))
                .limit(1);
            QuerySet::new()
                .plain(&parent_request)
                .plain(&prompts)
                .plain(&foreground_tool_calls)
                .render()
        };
        let response = access.read(&rendered).await?;
        let rows = response
            .get("data")
            .context("retry frontier query omitted data")?;
        let parents = rows["AgentRequest"]
            .as_array()
            .context("retry parent query omitted rows")?;
        anyhow::ensure!(
            parents.len() == 1
                && parents[0]["node_did"].as_str() == Some(request.node_did.as_str())
                && matches!(
                    RequestLifecycleState::parse_opt(parents[0]["lifecycle_state"].as_str()),
                    Some(RequestLifecycleState::Failed | RequestLifecycleState::Dead)
                ),
            "retry parent must be an exact terminal request in the same agent scope"
        );
        if parents[0]["session_id"].as_str() != Some(request.session_id.as_str()) {
            return Ok(false);
        }
        anyhow::ensure!(
            parents[0]["requester_did"].as_str() == request.requester_did.as_deref(),
            "retry continuation cannot cross requester scope"
        );
        anyhow::ensure!(
            rows["AgentToolCall"].as_array().is_some_and(Vec::is_empty),
            "retry parent still has unsettled foreground tool execution; wait for tool recovery before retrying"
        );
        let prompts = rows["AgentMessage"]
            .as_array()
            .context("retry input query omitted rows")?;
        anyhow::ensure!(
            prompts.len() <= 1,
            "retry parent has ambiguous authored input"
        );
        if !prompts.is_empty() {
            return Ok(true);
        }
        match parents[0]["retry_parent_request_doc_id"]
            .as_str()
            .filter(|id| !id.is_empty())
        {
            Some(id) => parent_id = id.to_owned(),
            None => return Ok(false),
        }
    }
}

#[cfg(feature = "embedded-node")]
pub(crate) async fn load_sequenced_history_projection(
    node: &EmbeddedNode,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    through_sequence: Option<u32>,
    after_sequence: Option<u32>,
    current_input_request_doc_id: Option<&str>,
) -> Result<Vec<SequencedMessage>> {
    let history = super::output::sequenced::load_sequenced_messages(
        node,
        session_id,
        node_did,
        requester_did,
        super::output::sequenced::SequencedMessageFilter {
            through_sequence,
            after_sequence,
            exclude_request_doc_id: current_input_request_doc_id,
            ..Default::default()
        },
    )
    .await?;

    tracing::debug!(session_id = %session_id, ?through_sequence, ?after_sequence, ?current_input_request_doc_id, count = history.len(), "loaded canonical history");
    Ok(history)
}

/// The newest `window` canonical sequence numbers of a session, oldest first.
pub async fn load_recent_sequenced_history_on(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    window: u32,
) -> Result<Vec<SequencedMessage>> {
    let newest = super::output::sequenced::newest_sequence_using(
        super::output::access::ReadAccess::Config(access),
        session_id,
        node_did,
        requester_did,
    )
    .await?;
    let Some(newest) = newest else {
        return Ok(Vec::new());
    };
    load_sequenced_history_projection_on(
        access,
        session_id,
        node_did,
        requester_did,
        None,
        newest.checked_sub(window),
        None,
    )
    .await
}

pub async fn load_sequenced_history_projection_on(
    access: &gents_store::config_client::ConfigAccess,
    session_id: &str,
    node_did: &str,
    requester_did: Option<&str>,
    through_sequence: Option<u32>,
    after_sequence: Option<u32>,
    current_input_request_doc_id: Option<&str>,
) -> Result<Vec<SequencedMessage>> {
    super::output::sequenced::load_sequenced_messages_using(
        super::output::access::ReadAccess::Config(access),
        session_id,
        node_did,
        requester_did,
        super::output::sequenced::SequencedMessageFilter {
            through_sequence,
            after_sequence,
            exclude_request_doc_id: current_input_request_doc_id,
            ..Default::default()
        },
    )
    .await
}
