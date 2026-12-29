use anyhow::{Context, Result};
use gents_store::config_client::ConfigAccess;
use serde::Serialize;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RetainedProviderReasoning {
    request_doc_id: String,
    reasoning_by_source: Vec<String>,
}

pub(super) async fn retained_provider_reasoning(
    access: &ConfigAccess,
    node_did: &str,
    session_id: &str,
    request_id: &str,
) -> Result<RetainedProviderReasoning> {
    use gents_protocol::output::rows::{decode_output_segment_row, AGENT_OUTPUT_SEGMENT_FIELDS};
    use gents_protocol::output::{
        reconstruction::{reconstruct_stream, ObservedSegment},
        OutputSource, PayloadRef, SourceClose, StreamPayload,
    };

    let node = gents_store::graphql::escape_graphql_string(node_did);
    let session = gents_store::graphql::escape_graphql_string(session_id);
    let logical = gents_store::graphql::escape_graphql_string(request_id);
    let filed_under = gents_protocol::session::filed_under_filter(node_did, session_id);
    let request_query = format!(
        r#"{{ AgentRequest(filter: {{ node_did: {{ _eq: "{node}" }}, session_id: {{ _eq: "{session}" }}, {filed_under}, request_id: {{ _eq: "{logical}" }} }}, limit: 2) {{ _docID }} }}"#
    );
    let response = access.execute(&request_query).await?;
    let requests = response["data"]["AgentRequest"]
        .as_array()
        .context("retained reasoning request lookup returned no rows")?;
    anyhow::ensure!(requests.len() == 1, "expected one exact physical request");
    let request_doc_id = requests[0]
        .get("_docID")
        .and_then(serde_json::Value::as_str)
        .context("request omitted physical _docID")?
        .to_owned();
    let physical = gents_store::graphql::escape_graphql_string(&request_doc_id);
    let segment_query = format!(
        r#"{{ AgentOutputSegment(filter: {{ node_did: {{ _eq: "{node}" }}, session_id: {{ _eq: "{session}" }}, {filed_under}, request_doc_id: {{ _eq: "{physical}" }} }}) {{ {AGENT_OUTPUT_SEGMENT_FIELDS} }} }}"#
    );
    let response = access.execute(&segment_query).await?;
    let values = response["data"]["AgentOutputSegment"]
        .as_array()
        .context("retained reasoning segment lookup returned no rows")?;
    let rows = values
        .iter()
        .map(|row| decode_output_segment_row(row).map_err(anyhow::Error::from))
        .collect::<Result<Vec<_>>>()?;
    let mut sources = Vec::new();
    for row in &rows {
        if matches!(&row.segment.source, OutputSource::ProviderTurn { .. })
            && !row.segment.source.is_auxiliary_audit()
            && !sources.contains(&row.segment.source)
        {
            sources.push(row.segment.source.clone());
        }
    }
    let mut reasoning_by_source = Vec::new();
    for source in sources {
        let facts = rows
            .iter()
            .filter(|row| row.segment.source == source)
            .collect::<Vec<_>>();
        let closes = facts
            .iter()
            .filter(|row| row.segment.close.is_some())
            .collect::<Vec<_>>();
        anyhow::ensure!(closes.len() == 1, "provider source lacks one exact closure");
        let SourceClose::Closed { stream_bytes, .. } = closes[0].segment.close.as_ref().unwrap()
        else {
            continue;
        };
        let observed = facts
            .iter()
            .map(|row| ObservedSegment {
                doc_id: &row.doc_id,
                segment: &row.segment,
            })
            .collect::<Vec<_>>();
        let mut reasoning = String::new();
        for stream in 0..stream_bytes.len() {
            let reconstructed = reconstruct_stream(
                &observed,
                &[],
                &[],
                &PayloadRef {
                    close_doc_id: closes[0].doc_id.clone(),
                    stream: stream as u32,
                },
            )?;
            if matches!(
                reconstructed.declaration.payload,
                StreamPayload::Reasoning | StreamPayload::ReasoningSummary
            ) {
                reasoning.push_str(&reconstructed.text);
            }
        }
        reasoning_by_source.push(reasoning);
    }
    Ok(RetainedProviderReasoning {
        request_doc_id,
        reasoning_by_source,
    })
}
