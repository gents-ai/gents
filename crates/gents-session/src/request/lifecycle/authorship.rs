use anyhow::{Context, Result};
use gents_protocol::document_query::fields::agent_request as request;
use gents_protocol::document_query::{Filter, Query, Selection};
use gents_protocol::row::AgentRequestRow;
use gents_store::config_client::ConfigAccess;
use rapidhash::RapidHashSet;

use super::RequestOrigin;

/// Compaction keeps what a user wrote, not what the runtime wrote for them.
pub async fn written_by_a_user(
    access: &ConfigAccess,
    node_did: &str,
    request_doc_ids: &[String],
) -> Result<RapidHashSet<String>> {
    let mut written = RapidHashSet::default();
    for chunk in request_doc_ids.chunks(128) {
        let response = access
            .read(
                &Query::select(
                    Selection::doc_id()
                        .field(request::REQUEST_ID)
                        .field(request::INPUT)
                        .field(request::CAUSED_BY_PARENT_REQUEST_DOC_ID)
                        .field(request::CAUSED_BY_PARENT_TOOL_CALL_DOC_ID)
                        .field(request::CAUSED_BY_TRIGGER_ID)
                        .field(request::CAUSED_BY_TRIGGER_KIND),
                )
                .filter(Filter::eq(request::NODE_DID, node_did))
                .filter(Filter::any_of(
                    request::DOC_ID,
                    chunk.iter().map(String::as_str),
                ))
                .render(),
            )
            .await
            .context("reading AgentRequest authorship")?;
        for row in
            crate::session::message_times::decode_rows::<AgentRequestRow>(&response, "AgentRequest")
                .context("decoding AgentRequest authorship")?
        {
            if matches!(
                super::request_origin(&row),
                RequestOrigin::GoalContinuation { .. } | RequestOrigin::BackgroundCompletion
            ) {
                continue;
            }
            if let Some(doc_id) = row.doc_id {
                written.insert(doc_id);
            }
        }
    }
    Ok(written)
}
