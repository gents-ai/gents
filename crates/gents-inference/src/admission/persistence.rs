use std::sync::Arc;

use anyhow::Result;
use defra_node::Node as EmbeddedNode;
use gents_loop::provider::completion::CachedInputTokensObservation;

use super::client::AdmissionError;
use super::controller::InferenceCallRecord;
use gents_store::config_client::session_children::{
    session_child_binding_for_request_in_txn, SessionChildSource,
};
use gents_store::graphql::escape_graphql_string;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ProviderCallUsage(pub gents_protocol::usage::TokenUsage);

pub(super) fn completion_persistence_error(error: impl Into<anyhow::Error>) -> AdmissionError {
    let error = error.into();
    AdmissionError(format!("persisting InferenceCall failed: {error:#}"))
}

fn call_access(
    node: &Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
) -> Result<gents_store::config_client::ConfigAccess> {
    let signer = call
        .agent_signer
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("inference call requires a managed Agent signer"))?;
    anyhow::ensure!(
        signer.did() == call.agent_did && signer.node_did() == call.node_did,
        "inference call differs from managed Agent signer"
    );
    Ok(
        gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            identity::Did::new(call.agent_did.clone())?,
            signer.clone(),
        )?,
    )
}

fn extract_inference_call_doc_id(data: Option<&serde_json::Value>) -> Result<String> {
    data.and_then(|data| data.get("add_InferenceCall"))
        .and_then(|value| {
            value
                .get("_docID")
                .and_then(|doc_id| doc_id.as_str())
                .or_else(|| {
                    value
                        .as_array()
                        .and_then(|rows| rows.first())
                        .and_then(|row| row.get("_docID"))
                        .and_then(|doc_id| doc_id.as_str())
                })
        })
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow::anyhow!("add_InferenceCall returned no _docID"))
}

async fn create_call_in_txn(
    txn: &gents_store::config_client::ConfigApplyTxn<'_>,
    call: &InferenceCallRecord,
    mutation: &str,
) -> Result<String> {
    let (session_doc_id, agent_did) = session_child_binding_for_request_in_txn(
        txn,
        &call.node_did,
        &call.session_id,
        call.requester_did.as_deref(),
        &call.request_doc_id,
        SessionChildSource::Request(call.request_purpose),
    )
    .await?;
    anyhow::ensure!(
        agent_did == call.agent_did,
        "inference call agent differs from session agent"
    );
    let response = txn.execute_local_response(mutation).await?;
    let doc_id = extract_inference_call_doc_id(response.data.as_ref())?;
    txn.add_resource_relationship(
        "InferenceCall",
        &doc_id,
        "parent",
        "sessions",
        &session_doc_id,
    )
    .await?;
    Ok(doc_id)
}

pub(super) async fn persist_call_queued(
    node: Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
) -> Result<String> {
    let now = chrono::Utc::now().to_rfc3339();
    let mutation = add_call_mutation(call, "queued", None, Some(&now), None, None, None)?;
    call_access(&node, call)?
        .transact_write("admission.persist_call_queued", |txn| {
            let mutation = &mutation;
            Box::pin(create_call_in_txn(txn, call, mutation))
        })
        .await
}

pub(super) async fn persist_call_started(
    node: Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
) -> Result<String, AdmissionError> {
    let now = chrono::Utc::now().to_rfc3339();
    let mutation = add_call_mutation(call, "running", None, Some(&now), Some(&now), None, None)
        .map_err(completion_persistence_error)?;
    call_access(&node, call)
        .map_err(completion_persistence_error)?
        .transact_write("admission.persist_call_started", |txn| {
            let mutation = &mutation;
            Box::pin(create_call_in_txn(txn, call, mutation))
        })
        .await
        .map_err(completion_persistence_error)
}

/// The persisted state a call starts running from (Lean
/// `InferenceCall.Persistence.mayStart`).
pub(super) const START_SOURCE: &str = "queued";

/// The persisted states a terminal write of `target` may replace, so the first
/// terminal outcome and its provider-limit verdict land in one write and later
/// observations are usage only (Lean
/// `InferenceCall.Persistence.mayInstallTerminal`).
pub(super) fn terminal_write_sources(target: &str) -> Option<&'static [&'static str]> {
    match target {
        "completed" | "failed" => Some(&["running"]),
        "cancelled" => Some(&["queued", "running"]),
        _ => None,
    }
}

pub(super) async fn persist_existing_call_running(
    node: Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
    doc_id: &str,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let call_id = escape_graphql_string(&call.call_id);
    let doc_id = escape_graphql_string(doc_id);
    let started_at = escape_graphql_string(&now);
    let mutation = format!(
        r#"mutation {{ update_InferenceCall(
            docID: "{doc_id}",
            filter: {{ call_id: {{ _eq: "{call_id}" }}, call_state: {{ _eq: "{START_SOURCE}" }} }},
            input: {{ call_state: "running", started_at: "{started_at}" }}
        ) {{ _docID }} }}"#
    );
    let response = call_access(&node, call)?
        .transact_write("admission.persist_existing_call_running", |txn| {
            let mutation = &mutation;
            Box::pin(async move { txn.execute_local_response(mutation).await })
        })
        .await?;
    anyhow::ensure!(
        !gents_store::graphql::rows::<serde_json::Value>(&response, "update_InferenceCall")?
            .is_empty(),
        "InferenceCall {} is no longer queued or is missing",
        call.call_id
    );
    Ok(())
}

pub(super) async fn persist_terminal_call(
    node: Arc<EmbeddedNode>,
    call: InferenceCallRecord,
    call_state: &str,
    failure_reason: Option<&str>,
    usage: Option<ProviderCallUsage>,
) -> Result<()> {
    let now = chrono::Utc::now().to_rfc3339();
    let mutation = add_call_mutation(
        &call,
        call_state,
        failure_reason,
        Some(&now),
        None,
        Some(&now),
        usage,
    )?;
    call_access(&node, &call)?
        .transact_write("admission.persist_terminal_call", |txn| {
            let mutation = &mutation;
            Box::pin(create_call_in_txn(txn, &call, mutation))
        })
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub async fn persist_existing_call_terminal(
    node: Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
    doc_id: &str,
    call_state: &str,
    failure_reason: Option<&str>,
    provider_limit: Option<gents_protocol::provider_limit::RecordedProviderLimit>,
    usage: Option<ProviderCallUsage>,
    cache_observation: CachedInputTokensObservation,
    first_token_at: Option<&str>,
) -> Result<()> {
    persist_existing_call_terminal_with_wire(
        node,
        call,
        doc_id,
        call_state,
        failure_reason,
        provider_limit,
        usage,
        cache_observation,
        first_token_at,
        None,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn persist_existing_call_terminal_with_wire(
    node: Arc<EmbeddedNode>,
    call: &InferenceCallRecord,
    doc_id: &str,
    call_state: &str,
    failure_reason: Option<&str>,
    provider_limit: Option<gents_protocol::provider_limit::RecordedProviderLimit>,
    usage: Option<ProviderCallUsage>,
    cache_observation: CachedInputTokensObservation,
    first_token_at: Option<&str>,
    wire: Option<&gents_loop::provider_activity::WireDiagnostics>,
) -> Result<()> {
    let Some(sources) = terminal_write_sources(call_state) else {
        anyhow::bail!("invalid terminal InferenceCall state: {call_state}");
    };
    let live_source = format!(
        "{{ _in: [{}] }}",
        sources
            .iter()
            .map(|source| format!("\"{source}\""))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let call_id = escape_graphql_string(&call.call_id);
    let doc_id = escape_graphql_string(doc_id);
    let ended_at = escape_graphql_string(&chrono::Utc::now().to_rfc3339());
    let failure_reason = optional_graphql_string("failure_reason", failure_reason);
    let provider_limit = provider_limit_fields(provider_limit);
    let (prompt_tokens, completion_tokens, cached_input_tokens) =
        usage_fields(usage, cache_observation)?;
    let first_token_at = optional_graphql_string("first_token_at", first_token_at);
    let wire_fields = wire_diagnostics_fields(wire);
    let mutation = format!(
        r#"mutation {{ update_InferenceCall(
            docID: "{doc_id}",
            filter: {{ call_id: {{ _eq: "{call_id}" }}, call_state: {live_source} }},
            input: {{ call_state: "{call_state}", {failure_reason} {provider_limit} ended_at: "{ended_at}",
                {prompt_tokens} {completion_tokens} {cached_input_tokens} {first_token_at} {wire_fields} }}
        ) {{ _docID }} }}"#
    );
    let response = call_access(&node, call)?
        .transact_write("admission.persist_existing_call_terminal", |txn| {
            let mutation = &mutation;
            Box::pin(async move { txn.execute_local_response(mutation).await })
        })
        .await?;
    if !gents_store::graphql::rows::<serde_json::Value>(&response, "update_InferenceCall")?
        .is_empty()
    {
        return Ok(());
    }

    let terminal_filter = format!(
        r#"_docID: {{ _eq: "{doc_id}" }}, call_id: {{ _eq: "{call_id}" }}, call_state: {{ _in: ["completed", "failed", "cancelled"] }}"#
    );
    let exists = if usage.is_some() {
        let mutation = format!(
            r#"mutation {{ update_InferenceCall(
                docID: "{doc_id}",
                filter: {{ {terminal_filter} }},
                input: {{ {prompt_tokens} {completion_tokens} {cached_input_tokens} {first_token_at} }}
            ) {{ _docID }} }}"#
        );
        let response = call_access(&node, call)?
            .transact_write("admission.persist_late_call_usage", |txn| {
                let mutation = &mutation;
                Box::pin(async move { txn.execute_local_response(mutation).await })
            })
            .await?;
        !gents_store::graphql::rows::<serde_json::Value>(&response, "update_InferenceCall")?
            .is_empty()
    } else {
        let query = format!(r#"{{ InferenceCall(filter: {{ {terminal_filter} }}) {{ _docID }} }}"#);
        let response = gents_store::config_client::ConfigAccess::transact_local_readonly(
            &node,
            Some(identity::Did::new(call.agent_did.clone())?),
            "inference.confirm_terminal_call",
            |txn| {
                let query = &query;
                Box::pin(async move { txn.execute_local_response(query).await })
            },
        )
        .await?;
        !gents_store::graphql::rows::<serde_json::Value>(&response, "InferenceCall")?.is_empty()
    };
    anyhow::ensure!(
        exists,
        "InferenceCall {} is missing or cannot transition to {call_state}",
        call.call_id
    );
    Ok(())
}

fn add_call_mutation(
    call: &InferenceCallRecord,
    call_state: &str,
    failure_reason: Option<&str>,
    queued_at: Option<&str>,
    started_at: Option<&str>,
    ended_at: Option<&str>,
    usage: Option<ProviderCallUsage>,
) -> Result<String> {
    let queued_at = optional_graphql_string("queued_at", queued_at);
    let started_at = optional_graphql_string("started_at", started_at);
    let ended_at = optional_graphql_string("ended_at", ended_at);
    let failure_reason = optional_graphql_string("failure_reason", failure_reason);
    let model_name = optional_graphql_string("model_name", call.model_name.as_deref());
    let profile_id = optional_graphql_string("profile_id", call.profile_id.as_deref());
    let (prompt_tokens, completion_tokens, cached_input_tokens) =
        usage_fields(usage, CachedInputTokensObservation::NotAvailable)?;
    Ok(format!(
        r#"mutation {{
            add_InferenceCall(input: {{
                call_id: "{call_id}",
                runtime_instance_id: "{runtime_instance_id}",
                request_id: "{request_id}",
                request_doc_id: "{request_doc_id}",
                session_id: "{session_id}",
                {model_name}
                {profile_id}
                call_seq: {call_seq},
                backend_id: "{backend_id}",
                agent_did: "{agent_did}",
                node_did: "{node_did}",
                call_kind: "{call_kind}",
                attempt: {attempt},
                call_state: "{call_state}",
                {failure_reason}
                {queued_at}
                {started_at}
                {ended_at}
                priority: 0,
                queue_depth_at_enqueue: {queue_depth_at_enqueue},
                controller_generation: {controller_generation},
                backend_config_fingerprint: "{backend_config_fingerprint}"
                {prompt_tokens}
                {completion_tokens}
                {cached_input_tokens}
            }}) {{ _docID }}
        }}"#,
        call_id = escape_graphql_string(&call.call_id),
        runtime_instance_id = escape_graphql_string(&call.runtime_instance_id),
        request_id = escape_graphql_string(&call.request_id),
        request_doc_id = escape_graphql_string(&call.request_doc_id),
        session_id = escape_graphql_string(&call.session_id),
        call_seq = call.call_seq,
        backend_id = escape_graphql_string(&call.backend_id),
        agent_did = escape_graphql_string(&call.agent_did),
        node_did = escape_graphql_string(&call.node_did),
        call_kind = call.call_kind.as_str(),
        attempt = call.attempt,
        call_state = call_state,
        failure_reason = failure_reason,
        queued_at = queued_at,
        started_at = started_at,
        ended_at = ended_at,
        queue_depth_at_enqueue = call.queue_depth_at_enqueue,
        controller_generation = call.controller_generation,
        backend_config_fingerprint = escape_graphql_string(&call.backend_config_fingerprint),
        prompt_tokens = prompt_tokens,
        completion_tokens = completion_tokens,
        cached_input_tokens = cached_input_tokens,
    ))
}

fn provider_limit_fields(
    limit: Option<gents_protocol::provider_limit::RecordedProviderLimit>,
) -> String {
    let Some(limit) = limit else {
        return String::new();
    };
    let resets_at = limit.resets_at.map(|at| at.to_rfc3339());
    let stated = |field: &str, value: Option<u64>| {
        value
            .map(|value| format!("{field}: {value},"))
            .unwrap_or_default()
    };
    format!(
        r#"provider_limit: "{}", {}{}{}{}"#,
        limit.verdict.as_str(),
        optional_graphql_string("provider_limit_resets_at", resets_at.as_deref()),
        stated(
            "provider_limit_window_minutes",
            limit.statement.window_minutes
        ),
        stated("provider_limit_tokens_used", limit.statement.tokens_used),
        stated("provider_limit_tokens_limit", limit.statement.tokens_limit),
    )
}

fn optional_graphql_string(field: &str, value: Option<&str>) -> String {
    value
        .map(|value| format!(r#"{field}: "{}","#, escape_graphql_string(value)))
        .unwrap_or_default()
}

fn wire_diagnostics_fields(
    wire: Option<&gents_loop::provider_activity::WireDiagnostics>,
) -> String {
    let Some(wire) = wire else {
        return String::new();
    };
    let http_status = wire
        .http_status
        .map(|status| format!("http_status: {status},"))
        .unwrap_or_default();
    let bytes_received = if wire.http_status.is_some() || wire.bytes_received > 0 {
        let bytes = wire.bytes_received.min(i64::MAX as u64);
        format!("bytes_received: {bytes},")
    } else {
        String::new()
    };
    let last_sse_event = optional_graphql_string("last_sse_event", wire.last_sse_event.as_deref());
    let finish_reason = optional_graphql_string("finish_reason", wire.finish_reason.as_deref());
    format!("{http_status} {bytes_received} {last_sse_event} {finish_reason}")
}

fn usage_fields(
    usage: Option<ProviderCallUsage>,
    cache_observation: CachedInputTokensObservation,
) -> Result<(String, String, String)> {
    use gents_protocol::usage::UsageCompleteness;
    let mut observed = usage.map(|usage| usage.0).unwrap_or_default();
    match cache_observation {
        CachedInputTokensObservation::NotAvailable => {}
        CachedInputTokensObservation::Unreported => observed.cached_input_tokens = None,
        CachedInputTokensObservation::Reported(tokens) => {
            observed.cached_input_tokens = Some(tokens)
        }
    }
    if let Err(error) = observed.validate() {
        tracing::warn!(%error, ?observed, "provider usage is invalid; retaining incomplete evidence");
    }
    let observed = observed.for_storage();
    let field = |name: &str, value: Option<u64>| {
        value
            .map(|value| format!("{name}: {value},"))
            .unwrap_or_default()
    };
    let completeness = match observed.completeness() {
        UsageCompleteness::Missing => "missing",
        UsageCompleteness::Partial => "partial",
        UsageCompleteness::Complete => "complete",
    };
    let details = format!(
        "{} {} {} {} usage_completeness: \"{completeness}\",",
        field("cached_input_tokens", observed.cached_input_tokens),
        field(
            "cache_creation_input_tokens",
            observed.cache_creation_input_tokens
        ),
        field("reasoning_output_tokens", observed.reasoning_output_tokens),
        field("provider_total_tokens", observed.provider_total_tokens),
    );
    Ok((
        field("prompt_tokens", observed.input_tokens),
        field("completion_tokens", observed.output_tokens),
        details,
    ))
}
