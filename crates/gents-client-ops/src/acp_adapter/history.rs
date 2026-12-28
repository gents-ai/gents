//! Paginated canonical transcript history replay for `session/load`.

use gents_protocol::operations::session::{SessionOperationError, SessionRef};
use gents_protocol::output::authored::is_output_obligation;
use gents_protocol::output::rows::is_runtime_context_key;
use gents_protocol::row::AgentToolCallRow;
use gents_protocol::session::SessionScope;
use gents_protocol::transcript::{present_message, PresentedMessageRole};
use gents_session::operations::session;
use gents_session::session::{load_canonical_message, load_tool_call_presentation};
use gents_session::views::transcript::{MessageRows, Scope, SequenceRange, ToolCallRows};
use gents_store::config_client::ConfigAccess;
use nuclei::sync::mpsc;
use rapidhash::{RapidHashMap, RapidHashSet};

use super::decision::{tool_status, GentsToolStatus};
use super::session::{parse_json_or_string, send_update, AcpError, SessionBridge, SessionRecord};
use super::wire::{
    tool_kind_for, ContentBlock, LoadSessionParams, LoadSessionResult, SessionUpdate,
    ToolCallContent,
};

const MESSAGE_PAGE_SIZE: u64 = 100;

pub(super) async fn load_session(
    bridge: &SessionBridge,
    session_id: String,
    params: LoadSessionParams,
    outgoing: &mpsc::Sender<String>,
) -> Result<LoadSessionResult, AcpError> {
    let cwd = SessionBridge::validate_cwd(&params.cwd)?;
    SessionBridge::reject_client_mcp_servers(&params.mcp_servers)?;

    let reference = SessionRef {
        node_did: bridge.node_did().to_owned(),
        session_id: session_id.clone(),
        requester_did: None,
    };
    let entry = match session::get(bridge.access(), &reference).await {
        Ok(entry) => entry,
        Err(SessionOperationError::NotFound { .. }) => {
            if let Some(mut existing) = bridge.session_record(&session_id) {
                existing.cwd = cwd;
                bridge.register_session(session_id, existing);
                return Ok(LoadSessionResult {});
            }
            return Err(AcpError::SessionNotFound(session_id));
        }
        Err(error) => return Err(AcpError::Runtime(error.to_string())),
    };

    let scope = SessionScope::from(&entry.session);
    let tool_rows = bridge
        .access()
        .read_view(&ToolCallRows::new(Scope::Session(scope.clone())))
        .await
        .map_err(AcpError::from_err)?;
    let mut tools_by_seq: RapidHashMap<i64, Vec<&AgentToolCallRow>> = RapidHashMap::default();
    let mut tools_by_request: RapidHashMap<String, Vec<&AgentToolCallRow>> =
        RapidHashMap::default();
    for tool in &tool_rows {
        if let Some(seq) = tool.message_sequence {
            tools_by_seq.entry(seq).or_default().push(tool);
        } else if let Some(req_doc) = tool.request_doc_id.as_deref() {
            tools_by_request
                .entry(req_doc.to_owned())
                .or_default()
                .push(tool);
        }
    }
    let mut emitted_tools: RapidHashSet<String> = RapidHashSet::default();

    let mut sequence = SequenceRange::All;
    loop {
        let mut view = MessageRows::new(Scope::Session(scope.clone()));
        view.sequence = sequence;
        view.limit = Some(MESSAGE_PAGE_SIZE);
        let page = bridge
            .access()
            .read_view(&view)
            .await
            .map_err(AcpError::from_err)?;
        let count = page.len() as u64;
        let mut last_seq = None;

        for row in &page {
            last_seq = Some(row.message.sequence);
            if is_runtime_context_key(&row.message.message_key)
                || is_output_obligation(
                    row.message.role,
                    row.message.request_doc_id.as_deref(),
                    &row.message.message_key,
                )
            {
                continue;
            }
            let Ok((_, native)) = load_canonical_message(
                bridge.access(),
                &row.doc_id,
                &scope.node_did,
                scope.requester_did.as_deref(),
            )
            .await
            else {
                tracing::warn!(
                    doc_id = %row.doc_id,
                    session_id = %scope.session_id,
                    "skipping unreadable canonical message during ACP session/load"
                );
                continue;
            };
            let presented = present_message(&native);
            match presented.role {
                PresentedMessageRole::User => {
                    if presented.has_visible_body() {
                        send_update(
                            outgoing,
                            &scope.session_id,
                            SessionUpdate::UserMessageChunk {
                                content: ContentBlock::text(&presented.body_markdown),
                            },
                        )
                        .await;
                    }
                }
                PresentedMessageRole::Assistant => {
                    if let Some(thought) = presented
                        .reasoning_markdown
                        .as_deref()
                        .filter(|thought| !thought.trim().is_empty())
                    {
                        send_update(
                            outgoing,
                            &scope.session_id,
                            SessionUpdate::AgentThoughtChunk {
                                content: ContentBlock::text(thought),
                            },
                        )
                        .await;
                    }
                    if let Some(seq_tools) = tools_by_seq.get(&i64::from(row.message.sequence)) {
                        for tool in seq_tools {
                            if emitted_tools.insert(tool.tool_call_key.clone()) {
                                replay_tool_call(bridge.access(), outgoing, &scope, tool).await;
                            }
                        }
                    }
                    if let Some(req_doc) = row.message.request_doc_id.as_deref() {
                        if let Some(req_tools) = tools_by_request.get(req_doc) {
                            for tool in req_tools {
                                if emitted_tools.insert(tool.tool_call_key.clone()) {
                                    replay_tool_call(bridge.access(), outgoing, &scope, tool).await;
                                }
                            }
                        }
                    }
                    if presented.has_visible_body() {
                        send_update(
                            outgoing,
                            &scope.session_id,
                            SessionUpdate::AgentMessageChunk {
                                content: ContentBlock::text(&presented.body_markdown),
                            },
                        )
                        .await;
                    }
                }
                PresentedMessageRole::Tool => {}
            }
        }

        if count < MESSAGE_PAGE_SIZE {
            break;
        }
        let Some(seq) = last_seq else {
            break;
        };
        sequence = SequenceRange::After(i64::from(seq));
    }

    bridge.register_session(
        entry.session.session_id,
        SessionRecord {
            cwd,
            agent_did: Some(entry.session.agent_did),
        },
    );
    Ok(LoadSessionResult {})
}

async fn replay_tool_call(
    access: &ConfigAccess,
    outgoing: &mpsc::Sender<String>,
    scope: &SessionScope,
    row: &AgentToolCallRow,
) {
    let tool_call_id = row.tool_call_key.clone();
    let tool_name = row.tool_name.as_deref().unwrap_or("tool").to_owned();
    let raw_status = row
        .lifecycle_state
        .as_deref()
        .or(row.status.as_deref())
        .unwrap_or("completed");
    let mapped_status = tool_status(GentsToolStatus::from_persisted(raw_status));
    let presentation = match row.doc_id.as_deref() {
        Some(doc_id) => load_tool_call_presentation(
            access,
            doc_id,
            &scope.node_did,
            &scope.session_id,
            scope.requester_did.as_deref(),
        )
        .await
        .ok(),
        None => None,
    };
    let raw_input = presentation
        .as_ref()
        .map(|p| parse_json_or_string(&p.arguments));
    let output_text = presentation
        .as_ref()
        .and_then(|p| p.result.as_ref().or(p.live_output.as_ref()));
    let raw_output = output_text.map(|text| parse_json_or_string(text));
    let content = output_text
        .map(|text| {
            vec![ToolCallContent::Content {
                content: ContentBlock::text(text),
            }]
        })
        .unwrap_or_default();
    send_update(
        outgoing,
        &scope.session_id,
        SessionUpdate::ToolCall {
            tool_call_id,
            title: tool_name.clone(),
            kind: tool_kind_for(&tool_name),
            status: mapped_status,
            raw_input,
            raw_output,
            content,
        },
    )
    .await;
}
