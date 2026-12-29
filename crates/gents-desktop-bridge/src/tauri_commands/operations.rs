use gents_store::client_error::BridgeError;

use anyhow::Context;
use std::sync::Arc;

use crate::client_runtime::ClientRuntime;
use chrono::Utc;
use gents_protocol::job::{JobControlOutcome, JobState, JobView};
use gents_protocol::process_control::{OperatorProcessControlRequest, ProcessControlOutcome};
use gents_store::config_client::ConfigAccess;
use tauri::State;

use crate::commands::mcp_health::{load_mcp_services_with_health, probe_mcp_service};
use crate::snapshot::operations_snapshot::{
    project_backgrounded_tools, stuck_diagnostics_from_tool_calls, ToolCallRow,
};
use crate::state::{current_core, DesktopAppState};
use crate::types::{
    BackendHealthView, DesktopInterruptRequest, DesktopJobControlRequest,
    DesktopOperationsSnapshot, DesktopOperationsSnapshotRequest, DesktopProbeMcpServiceRequest,
    DesktopSessionProvenanceRequest, InferenceCallSummaryView, InterruptRequestResult,
    MCPServiceHealthView, McpServiceProbeResult, RuntimeLivenessView, SessionProvenanceView,
};

const BACKGROUND_TOOL_CALL_LIMIT: usize = 256;

const RECENT_CALLS_PER_BACKEND: usize = 10;

const RECENT_CALLS_PER_QUERY: usize = 32;

#[tauri::command]
pub async fn desktop_operations_snapshot<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    request: DesktopOperationsSnapshotRequest,
) -> Result<DesktopOperationsSnapshot, BridgeError>
where
    R: tauri::Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge not initialized"))?;
    let node_did = state
        .window_command_node(window.label(), request.node_did.as_deref())
        .ok_or_else(|| BridgeError::untyped("no node selected; pass nodeDid explicitly"))?;

    let endpoint = core
        .operator_observation_graphql(&node_did)
        .ok_or_else(|| {
            BridgeError::untyped(format!(
                "runtime {node_did} has no authenticated database endpoint"
            ))
        })?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        let access = ConfigAccess::Graphql(endpoint.clone());
        let (tool_call_rows, status) = futures::future::join(
            fetch_background_tool_calls(&access, &node_did),
            gents_observe::client_runtime::fetch_runtime_status_for_node(&endpoint, &node_did),
        )
        .await;
        let tool_call_rows = tool_call_rows?;
        let liveness = status.and_then(|status| {
            serde_json::from_value::<RuntimeLivenessView>(
                status
                    .get("liveness")
                    .cloned()
                    .context("runtime status has no liveness observation")?,
            )
            .context("decoding runtime liveness")
        });
        let (liveness, liveness_unavailable_reason) = match liveness {
            Ok(liveness) => (Some(liveness), None),
            Err(error) => (None, Some(format!("{error:#}"))),
        };
        let unavailable = RuntimeLivenessView {
            expired_processing_count: 0,
            requests: Vec::new(),
            active_tool_calls: Vec::new(),
            active_native_executors_available: false,
            active_native_executors: Vec::new(),
        };
        let backgrounded_tools =
            project_backgrounded_tools(&tool_call_rows, liveness.as_ref().unwrap_or(&unavailable));
        let stuck_diagnostics = stuck_diagnostics_from_tool_calls(&tool_call_rows);

        Ok(DesktopOperationsSnapshot {
            fetched_at: Utc::now().to_rfc3339(),
            node_did: Some(node_did),
            liveness,
            liveness_unavailable_reason,
            backgrounded_tools,
            stuck_diagnostics,
        })
    })
    .await
}

async fn fetch_background_tool_calls(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Vec<ToolCallRow>, BridgeError> {
    let mut view = gents_session::views::transcript::ToolCallRows::background(
        gents_session::views::transcript::Scope::Node(node_did.to_owned()),
    );
    view.limit = Some(BACKGROUND_TOOL_CALL_LIMIT as u64);
    let rows = access
        .read_view(&view)
        .await
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;
    Ok(rows
        .into_iter()
        .map(|row| ToolCallRow {
            tool_call_doc_id: row.doc_id,
            request_id: row.request_id.unwrap_or_default(),
            tool_call_id: row.tool_call_id.unwrap_or_default(),
            tool_name: row.tool_name.unwrap_or_default(),
            lifecycle_state: row.lifecycle_state,
            status: row.status,
            started_at: row.started_at,
            completed_at: row.completed_at,
            deadline_at: row.deadline_at,
            await_mode: row.await_mode,
            stuck_since: row.stuck_since,
            job: row.job_pin.is_some(),
        })
        .collect())
}

#[cfg(test)]
mod background_tool_query_tests {
    use super::*;

    #[test]
    fn runtime_liveness_decodes_native_names_and_keeps_product_names() {
        let view: RuntimeLivenessView = serde_json::from_value(serde_json::json!({
            "expired_processing_count": 0,
            "requests": [{
                "request_id": "req-unobserved",
                "claimed_at": "2026-11-04T00:00:00Z",
                "deadline": null,
                "deadline_expired": false,
                "deadline_age_ms": null,
                "last_progress_at": null,
                "last_progress_age_ms": null,
                "progress_observation": "unavailable",
                "request_hop": 0,
                "caused_by_parent_request_id": null,
                "caused_by_trigger_kind": null
            }],
            "active_tool_calls": [],
            "active_native_executors_available": true,
            "active_native_executors": [{ "id": 7, "pid": 42, "argv0": "runtime-task", "tool_name": "Bash", "started_at": "2026-11-04T00:00:00Z", "age_ms": 10 }]
        })).unwrap();
        assert_eq!(view.requests[0].last_progress_age_ms, None);
        assert_eq!(
            view.requests[0].progress_observation,
            Some(crate::types::ProgressObservationView::Unavailable)
        );
        assert_eq!(view.active_native_executors[0].pid, 42);
        let product = serde_json::to_value(view).unwrap();
        assert_eq!(
            product["requests"][0].get("lastProgressAgeMs"),
            Some(&serde_json::Value::Null)
        );
        assert_eq!(
            product["requests"][0].get("progressObservation"),
            Some(&serde_json::json!("unavailable"))
        );
        assert_eq!(product["activeNativeExecutors"][0]["toolName"], "Bash");
        assert!(product.get("active_native_executors").is_none());
    }
}

#[tauri::command]
pub async fn desktop_session_provenance<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    mut request: DesktopSessionProvenanceRequest,
) -> Result<SessionProvenanceView, BridgeError>
where
    R: tauri::Runtime,
{
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge has not finished bootstrapping"))?;
    request.node_did = state.window_command_node(window.label(), request.node_did.as_deref());
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::provenance::session_provenance_request(&core, request)
            .await
            .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await
}

#[tauri::command]
pub async fn desktop_interrupt_request<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
    mut request: DesktopInterruptRequest,
) -> Result<InterruptRequestResult, BridgeError>
where
    R: tauri::Runtime,
{
    let core = crate::state::current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    request.node_did = state.window_command_node(window.label(), request.node_did.as_deref());
    tracing::info!(
        target: "gents_desktop::interrupt",
        request_id = %request.request_id,
        node_did = %request.node_did.as_deref().unwrap_or(""),
        "desktop interrupt action received"
    );
    let result = crate::runtime_setup::run_bridge_on_edge(async move {
        crate::interrupt::interrupt_request(&core, &request).await
    })
    .await;
    match &result {
        Ok(result) => tracing::info!(
            target: "gents_desktop::interrupt",
            request_id = %result.request_id,
            accepted = result.accepted,
            already_interrupted = result.already_interrupted,
            interrupted_at = %result.interrupted_at.as_deref().unwrap_or(""),
            "desktop interrupt action completed"
        ),
        Err(error) => tracing::warn!(
            target: "gents_desktop::interrupt",
            error = %error,
            "desktop interrupt action failed"
        ),
    }
    result
}

#[tauri::command]
pub async fn desktop_job_control(
    state: State<'_, DesktopAppState>,
    request: DesktopJobControlRequest,
) -> Result<JobControlOutcome, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    tracing::info!(
        target: "gents_desktop::job_control",
        tool_call_doc_id = %request.tool_call_doc_id,
        action = ?request.action,
        "desktop job control received"
    );
    let tool_call_doc_id = request.tool_call_doc_id.clone();
    let result = crate::runtime_setup::run_bridge_on_edge(async move {
        crate::job_control::job_control(&core, &request).await
    })
    .await;
    match &result {
        Ok(outcome) => tracing::info!(
            target: "gents_desktop::job_control",
            tool_call_doc_id = %tool_call_doc_id,
            outcome = ?outcome,
            "desktop job control completed"
        ),
        Err(error) => tracing::warn!(
            target: "gents_desktop::job_control",
            tool_call_doc_id = %tool_call_doc_id,
            %error,
            "desktop job control failed"
        ),
    }
    result
}

#[tauri::command]
pub async fn desktop_jobs_list(
    state: State<'_, DesktopAppState>,
    node_did: String,
    states: Option<Vec<JobState>>,
    plugin: Option<String>,
    session_id: Option<String>,
) -> Result<Vec<JobView>, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::job_view::jobs_list(
            &core,
            gents_protocol::operations::job::JobListInput {
                node_did,
                states,
                plugin,
                session_id,
            },
        )
        .await
    })
    .await
}

#[tauri::command]
pub async fn desktop_job_view(
    state: State<'_, DesktopAppState>,
    node_did: String,
    address: Option<String>,
    row_doc_id: Option<String>,
) -> Result<JobView, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::job_view::job_view(&core, &node_did, address, row_doc_id).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_process_control(
    state: State<'_, DesktopAppState>,
    request: OperatorProcessControlRequest,
) -> Result<ProcessControlOutcome, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::process_control::process_control(&core, &request).await
    })
    .await
}

#[tauri::command]
pub async fn desktop_list_backends_with_health<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<BackendHealthView>, BridgeError>
where
    R: tauri::Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let node_did = state.window_command_node(window.label(), None);
    crate::runtime_setup::run_bridge_on_edge(async move {
        list_backends_with_health_for_core(core, node_did).await
    })
    .await
}

/// The backends of `node_did`, the calling window's node.
pub async fn list_backends_with_health_for_core(
    core: Arc<ClientRuntime>,
    node_did: Option<String>,
) -> Result<Vec<BackendHealthView>, BridgeError> {
    let node_did = node_did.ok_or_else(|| BridgeError::untyped("no runtime selected"))?;
    let endpoint = core
        .operator_observation_graphql(&node_did)
        .ok_or_else(|| {
            BridgeError::untyped(format!(
                "runtime {node_did} has no authenticated database endpoint"
            ))
        })?;
    let access = ConfigAccess::Graphql(endpoint);
    let backends = gents_inference::views::backends::read_inventory(
        &access,
        &gents_inference::views::backends::BackendList::new(&node_did),
    )
    .await
    .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;

    if backends.is_empty() {
        return Ok(Vec::new());
    }
    let mut decoded = Vec::with_capacity(backends.len());
    for row in backends {
        let backend = row
            .metadata
            .into_backend()
            .map_err(|error| BridgeError::untyped(error.to_string()))?;
        decoded.push((backend, row.observation));
    }
    let backend_ids = decoded
        .iter()
        .map(|(backend, _)| backend.backend_id.as_str())
        .collect::<Vec<_>>();
    let recent_calls_by_backend = fetch_recent_calls_for_backends(&access, &node_did, &backend_ids)
        .await
        .map_err(|err| err.to_string())?;

    let mut views = Vec::with_capacity(decoded.len());
    for ((backend, observation), recent_calls) in decoded.into_iter().zip(recent_calls_by_backend) {
        let probe_status = observation
            .as_ref()
            .and_then(|row| row.probe_status.clone())
            .unwrap_or_else(|| "unknown".to_string());
        let display_state = observation
            .as_ref()
            .map(|row| row.display_state(backend.enabled))
            .unwrap_or_else(|| {
                if backend.enabled {
                    "unknown"
                } else {
                    "disabled"
                }
            })
            .to_string();
        let display_state = serde_json::from_value(serde_json::Value::String(display_state))
            .map_err(|error| format!("invalid backend display state: {error}"))?;
        let catalog_scope = backend
            .auth
            .uses_node_oauth()
            .then_some(backend.node_did.as_str());
        let models = observation
            .as_ref()
            .map(|row| row.catalog_for(catalog_scope))
            .transpose()
            .map_err(|err| err.to_string())?
            .flatten()
            .map(|catalog| {
                catalog
                    .models
                    .iter()
                    .map(|model| model.model_name.clone())
                    .collect()
            })
            .unwrap_or_default();
        let max_concurrent = backend.effective_max_concurrent();
        let max_queue_depth = backend.effective_max_queue_depth();
        views.push(BackendHealthView {
            backend_id: backend.backend_id,
            name: backend.name,
            provider_kind: backend.provider_kind.as_str().to_string(),
            endpoint: backend.endpoint,
            enabled: backend.enabled,
            probe_status,
            display_state,
            last_probe: observation.and_then(|row| row.last_probe),
            max_concurrent,
            max_queue_depth,
            models,
            recent_calls,
        });
    }
    Ok(views)
}

async fn fetch_recent_calls_for_backends(
    access: &dyn gents_store::config_client::ConfigRead,
    node_did: &str,
    backend_ids: &[&str],
) -> Result<Vec<Vec<InferenceCallSummaryView>>, anyhow::Error> {
    if backend_ids.is_empty() {
        return Ok(Vec::new());
    }
    let views = backend_ids
        .iter()
        .map(|backend_id| {
            gents_inference::views::activity::InferenceCalls::new(node_did)
                .recent_backend(*backend_id)
                .limit(RECENT_CALLS_PER_BACKEND as u64)
        })
        .collect::<Vec<_>>();
    let mut recent_calls_by_backend = Vec::with_capacity(views.len());
    for chunk in views.chunks(RECENT_CALLS_PER_QUERY) {
        let chunk_rows = gents_store::views::read_views(access, chunk)
            .await
            .with_context(|| format!("list InferenceCall for backends on {node_did}"))?;
        recent_calls_by_backend.extend(
            chunk_rows
                .into_iter()
                .map(|rows| rows.into_iter().map(parse_call_row).collect::<Vec<_>>()),
        );
    }
    Ok(recent_calls_by_backend)
}

fn parse_call_row(
    row: gents_inference::views::activity::InferenceCallRow,
) -> InferenceCallSummaryView {
    InferenceCallSummaryView {
        call_id: row.call_id,
        call_seq: row.call_seq.unwrap_or_default(),
        call_kind: row.call_kind.unwrap_or_default(),
        call_state: row.call_state,
        failure_reason: row.failure_reason,
        queued_at: row.queued_at,
        started_at: row.started_at,
        ended_at: row.ended_at,
        queue_depth_at_enqueue: row.queue_depth_at_enqueue,
        prompt_tokens: row.usage.prompt_tokens,
        completion_tokens: row.usage.completion_tokens,
        cached_input_tokens: row.usage.cached_input_tokens,
        cache_creation_input_tokens: row.usage.cache_creation_input_tokens,
        reasoning_output_tokens: row.usage.reasoning_output_tokens,
        provider_total_tokens: row.usage.provider_total_tokens,
        usage_completeness: row.usage.usage_completeness.map(|value| match value {
            gents_protocol::usage::UsageCompleteness::Missing => "missing".to_owned(),
            gents_protocol::usage::UsageCompleteness::Partial => "partial".to_owned(),
            gents_protocol::usage::UsageCompleteness::Complete => "complete".to_owned(),
        }),
    }
}

#[tauri::command]
pub async fn desktop_list_mcp_services_with_health<R>(
    window: tauri::WebviewWindow<R>,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<MCPServiceHealthView>, BridgeError>
where
    R: tauri::Runtime,
{
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    let node_did = state.window_command_node(window.label(), None);
    crate::runtime_setup::run_bridge_on_edge(async move {
        list_mcp_services_with_health_for_core(core, node_did).await
    })
    .await
}

/// The MCP services of `node_did`, the calling window's node.
pub async fn list_mcp_services_with_health_for_core(
    core: Arc<ClientRuntime>,
    node_did: Option<String>,
) -> Result<Vec<MCPServiceHealthView>, BridgeError> {
    load_mcp_services_with_health(core.as_ref(), node_did.as_deref())
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
}

#[tauri::command]
pub async fn desktop_probe_mcp_service(
    state: State<'_, DesktopAppState>,
    request: DesktopProbeMcpServiceRequest,
) -> Result<McpServiceProbeResult, BridgeError> {
    let Some(core) = current_core(&state) else {
        return Err(BridgeError::untyped("desktop client is not running"));
    };
    crate::runtime_setup::run_bridge_on_edge(async move {
        probe_mcp_service_for_core(core, request).await
    })
    .await
}

pub(crate) async fn probe_mcp_service_for_core(
    core: Arc<ClientRuntime>,
    request: DesktopProbeMcpServiceRequest,
) -> Result<McpServiceProbeResult, BridgeError> {
    probe_mcp_service(core.as_ref(), &request.node_did, &request.service_id)
        .await
        .map_err(|error| BridgeError::untyped(error.to_string()))
}

#[tauri::command]
pub async fn desktop_background_tool(
    state: State<'_, DesktopAppState>,
    request: crate::types::DesktopBackgroundToolRequest,
) -> Result<bool, BridgeError> {
    let core = current_core(&state)
        .ok_or_else(|| BridgeError::untyped("desktop bridge core not initialized"))?;
    crate::runtime_setup::run_bridge_on_edge(async move {
        crate::commands::background_tool(core.as_ref(), request)
            .await
            .map_err(|error| BridgeError::untyped(error.to_string()))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client_test_support::mock_server::matchers::{method, path};
    use crate::client_test_support::mock_server::{Mock, MockServer, Request, ResponseTemplate};
    use gents_store::client_journal::paths::DesktopPaths;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn fetch_recent_calls_for_backends_batches_and_chunks_at_32() {
        let server = MockServer::start().await;
        let max_views_per_query = Arc::new(AtomicUsize::new(0));
        let max_views = Arc::clone(&max_views_per_query);
        Mock::given(method("POST"))
            .and(path("/api/v0/graphql"))
            .respond_with(move |request: &Request| {
                let body: serde_json::Value = request.body_json().unwrap();
                let document = body["query"].as_str().unwrap_or_default();
                let variables = &body["variables"];
                let mut data = serde_json::Map::new();
                let mut count = 0usize;
                for (alias, rest) in document
                    .match_indices("view_")
                    .filter_map(|(start, _)| document[start..].split_once(": "))
                {
                    count += 1;
                    let backend_id = rest
                        .split("backend_id: {_eq: $")
                        .nth(1)
                        .and_then(|after| after.split('}').next())
                        .and_then(|var| variables.get(var))
                        .and_then(serde_json::Value::as_str)
                        .expect("backend_id variable");
                    data.insert(
                        alias.to_owned(),
                        serde_json::json!([{
                            "node_did": "did:test:node",
                            "call_id": format!("call-{backend_id}"),
                            "call_seq": 1,
                            "call_kind": "inference",
                            "call_state": "completed",
                        }]),
                    );
                }
                max_views.fetch_max(count, Ordering::SeqCst);
                ResponseTemplate::new(200).set_body_json(serde_json::json!({ "data": data }))
            })
            .mount(&server)
            .await;
        let reader_identity = tokio::task::spawn_blocking(|| {
            gents_store::test_support::test_identity("recent-calls-reader")
        })
        .await
        .unwrap();
        let access = ConfigAccess::Graphql(
            gents_store::config_client::GraphqlEndpoint::with_authenticated_delegation(
                format!("{}/api/v0/graphql", server.uri()),
                "Bearer fixture",
                gents_store::identity::NodeIdentity::did(&reader_identity)
                    .parse()
                    .unwrap(),
            )
            .unwrap(),
        );

        let reads = crate::test_support::CountingRead::new(access.clone());
        let empty = fetch_recent_calls_for_backends(&reads, "did:test:node", &[])
            .await
            .unwrap();
        assert!(empty.is_empty());
        assert_eq!(reads.queries(), 0);

        let two = fetch_recent_calls_for_backends(&reads, "did:test:node", &["b0", "b1"])
            .await
            .unwrap();
        assert_eq!(reads.queries(), 1);
        assert_eq!(two.len(), 2);
        assert_eq!(two[0][0].call_id, "call-b0");
        assert_eq!(two[1][0].call_id, "call-b1");

        let reads = crate::test_support::CountingRead::new(access);
        let names = (0..33).map(|i| format!("b{i:02}")).collect::<Vec<_>>();
        let refs = names.iter().map(String::as_str).collect::<Vec<_>>();
        let many = fetch_recent_calls_for_backends(&reads, "did:test:node", &refs)
            .await
            .unwrap();
        assert_eq!(reads.queries(), 2);
        assert_eq!(max_views_per_query.load(Ordering::SeqCst), 32);
        assert_eq!(many.len(), 33);
        assert_eq!(many[0][0].call_id, "call-b00");
        assert_eq!(many[32][0].call_id, "call-b32");
    }

    #[tokio::test]
    async fn list_backends_with_health_for_core_batches_recent_calls_into_one_query() {
        let node_key = Arc::new(
            tokio::task::spawn_blocking(|| {
                gents_store::test_support::test_identity("backend-batch-node")
            })
            .await
            .unwrap(),
        );
        let node_did = gents_store::identity::NodeIdentity::did(node_key.as_ref()).to_owned();
        let tempdir = tempfile::tempdir().unwrap();
        let core = Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(tempdir.path()),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let server = MockServer::start().await;
        let inference_call_queries = Arc::new(AtomicUsize::new(0));
        let call_counter = Arc::clone(&inference_call_queries);
        let backend_node = node_did.clone();
        Mock::given(method("POST"))
            .and(path("/api/v0/tx"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(serde_json::json!({ "id": "tx-backends" })),
            )
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/tx/tx-backends"))
            .respond_with(ResponseTemplate::new(200))
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/api/v0/graphql"))
            .respond_with(move |request: &Request| {
                let body: serde_json::Value = request.body_json().unwrap();
                let query = body["query"].as_str().unwrap_or_default();
                let variables = &body["variables"];
                if query.contains("view_0: InferenceCall(") {
                    call_counter.fetch_add(1, Ordering::SeqCst);
                    let mut data = serde_json::Map::new();
                    for (alias, rest) in query
                        .match_indices("view_")
                        .filter_map(|(start, _)| query[start..].split_once(": "))
                    {
                        let backend_id = rest
                            .split("backend_id: {_eq: $")
                            .nth(1)
                            .and_then(|after| after.split('}').next())
                            .and_then(|var| variables.get(var))
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        data.insert(
                            alias.to_owned(),
                            serde_json::json!([{
                                "node_did": backend_node,
                                "call_id": format!("call-{backend_id}"),
                                "call_seq": 1,
                                "call_kind": "inference",
                                "call_state": "completed",
                            }]),
                        );
                    }
                    return ResponseTemplate::new(200)
                        .set_body_json(serde_json::json!({ "data": data }));
                }
                let metadata_row = |id: &str, name: &str, endpoint: &str| {
                    serde_json::json!({
                        "_docID": format!("{id}-doc"),
                        "node_did": backend_node,
                        "backend_id": id,
                        "name": name,
                        "provider_kind": "OpenAiCompatible",
                        "openai_wire_api": null,
                        "endpoint": endpoint,
                        "auth_kind": "unauthenticated",
                        "credential_id": null,
                        "credential_version": null,
                        "environment_variable": null,
                        "oauth_account_ref": null,
                        "oauth_allow_overage": null,
                        "claude_platform": null,
                        "client_version": null,
                        "connect_timeout_secs": null,
                        "discovery_timeout_secs": null,
                        "request_timeout_secs": null,
                        "max_concurrent": null,
                        "max_queue_depth": null,
                        "enabled": true,
                        "tags": [],
                    })
                };
                let rows = serde_json::json!({
                    "Node": [{
                        "_docID": "node-doc",
                        "node_did": backend_node,
                        "display_name": "Node",
                        "enabled": true,
                    }],
                    "InferenceBackendMetadata": [
                        metadata_row("backend-1", "One", "http://localhost:1111/v1"),
                        metadata_row("backend-2", "Two", "http://localhost:2222/v1"),
                    ],
                    "InferenceBackendObservation": [],
                });
                ResponseTemplate::new(200).set_body_json(
                    gents_store::test_support::wire_database::answer(&rows, query),
                )
            })
            .mount(&server)
            .await;
        let status_node = node_did.clone();
        let status_key = Arc::clone(&node_key);
        Mock::given(method("GET"))
            .and(path("/status"))
            .respond_with(move |request: &Request| {
                ResponseTemplate::new(200).set_body_json(
                    gents_store::test_support::local_home_status_now(
                        &status_node,
                        &|payload| status_key.sign_now(payload).unwrap(),
                        request.url.query(),
                    ),
                )
            })
            .mount(&server)
            .await;
        core.connect_runtime(gents_protocol::runtime_connection::RuntimeConnection {
            node_did: node_did.clone(),
            label: "Node".to_owned(),
            graphql: format!("{}/api/v0/graphql", server.uri()),
            local_node_home: Some("/tmp/test-backend-batch-home".to_owned()),
            access_request: None,
            access_state: None,
        })
        .await
        .unwrap();
        core.refresh_node(&node_did).await.unwrap();

        let views = list_backends_with_health_for_core(Arc::clone(&core), Some(node_did))
            .await
            .unwrap();
        assert_eq!(inference_call_queries.load(Ordering::SeqCst), 1);
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].backend_id, "backend-1");
        assert_eq!(views[0].recent_calls[0].call_id, "call-backend-1");
        assert_eq!(views[1].backend_id, "backend-2");
        assert_eq!(views[1].recent_calls[0].call_id, "call-backend-2");

        core.shutdown().await.unwrap();
    }
}
