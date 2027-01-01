use gents_protocol::node_readiness::{
    project_node_readiness_summary_with_storage, AgentReadinessUnavailableReason,
    AgentReadinessUnknownReason, ProjectedNodeReadinessSummary, RuntimeStorageObservation,
};
use serde_json::{json, Value};

use crate::http::prometheus::store::MetricsQueryData;
use crate::http::router::RuntimeHttpState;
use crate::http::version::version_response;

const SERVICE_NAME: &str = "gents";

pub fn render_healthz_payload(
    state: &RuntimeHttpState,
    data: Option<&MetricsQueryData>,
    error: Option<String>,
) -> Value {
    render_healthz_payload_at(
        state,
        data,
        error,
        chrono::Utc::now(),
        state.storage_observation(),
    )
}

pub(crate) const STORAGE_UNAVAILABLE_RECOVERY: &str =
    "runtime storage is unavailable; free disk space, then restart this node with the same history folder";

fn render_healthz_payload_at(
    state: &RuntimeHttpState,
    data: Option<&MetricsQueryData>,
    error: Option<String>,
    _observed_at: chrono::DateTime<chrono::Utc>,
    storage: RuntimeStorageObservation,
) -> Value {
    let version = version_response();
    let uptime_seconds = state.started_instant.elapsed().as_secs();

    match data {
        Some(data) => {
            let local_runtime = data
                .node_runtimes
                .iter()
                .find(|runtime| runtime.node_did == state.node_did);
            let local_readiness_row = data
                .node_readiness
                .iter()
                .find(|row| row.node_did == state.node_did);
            let readiness = project_node_readiness_summary_with_storage(
                local_readiness_row,
                &state.node_did,
                storage,
            );
            let storage_unavailable = matches!(
                readiness,
                ProjectedNodeReadinessSummary::Unknown(
                    AgentReadinessUnknownReason::StorageUnavailable
                )
            );
            let runtime_ready = matches!(&readiness, ProjectedNodeReadinessSummary::Observed(_));
            let runtime_degraded = match &readiness {
                ProjectedNodeReadinessSummary::Observed(summary) => !summary.is_ready(),
                ProjectedNodeReadinessSummary::Unknown(_) => true,
            };
            // Measured backend health is never persisted to `InferenceBackend`,
            // so degradation comes only from the readiness projection.
            let backend_degraded = match &readiness {
                ProjectedNodeReadinessSummary::Observed(summary) => {
                    summary.unavailable_agents.values().any(|reason| {
                        matches!(
                            reason,
                            AgentReadinessUnavailableReason::BackendTemporarilyUnavailable
                                | AgentReadinessUnavailableReason::BackendDisabled
                        )
                    })
                }
                ProjectedNodeReadinessSummary::Unknown(_) => false,
            };
            let liveness_degraded = data.liveness.expired_processing_count > 0;
            let ok = runtime_ready;
            let status = if !runtime_ready {
                "unhealthy"
            } else if runtime_degraded || backend_degraded || liveness_degraded {
                "degraded"
            } else {
                "ok"
            };
            let runtime_status = if runtime_ready {
                if runtime_degraded {
                    "degraded"
                } else {
                    "ok"
                }
            } else {
                "unhealthy"
            };
            let backend_status = if backend_degraded { "degraded" } else { "ok" };
            let liveness_status = if liveness_degraded { "degraded" } else { "ok" };
            let mut runtime_check = json!({
                "status": runtime_status,
                "ready": runtime_ready,
                "count": usize::from(local_readiness_row.is_some()),
            });
            // Why the runtime is not ready, in the readiness reason code
            // (`router_failed`, `process_not_ready`, `readiness_missing`, ...),
            // as the storage check carries its own; absent while ready.
            if let ProjectedNodeReadinessSummary::Unknown(reason) = &readiness {
                runtime_check["reason"] =
                    serde_json::to_value(reason).expect("readiness reason serializes");
            }

            let checks = json!({
                    "http": {
                        "status": "ok",
                    },
                    "graphql": {
                        "status": "ok",
                        "endpoint": state.graphql,
                    },
                    "runtime": runtime_check,
                    "storage": if storage_unavailable {
                        json!({
                            "status": "unhealthy",
                            "writable": false,
                            "reason": "storage_unavailable",
                            "recovery": STORAGE_UNAVAILABLE_RECOVERY,
                        })
                    } else {
                        json!({ "status": "ok", "writable": true })
                    },
                    "backends": {
                        "status": backend_status,
                        "count": data.inference_backends.len(),
                    },
                    "liveness": {
                        "status": liveness_status,
                        "active_request_count": data.liveness.active_request_ids.len(),
                        "active_tool_call_count": data.liveness.active_tool_calls.len(),
                        "active_native_executors_available": data.liveness.active_native_executors_available,
                        "active_native_executor_count": data.liveness.active_native_executors.len(),
                        "expired_processing_count": data.liveness.expired_processing_count,
                    },
            });

            json!({
                "status": status,
                "ok": ok,
                "service": SERVICE_NAME,
                "version": version.version,
                "started_at": state.started_at,
                "uptime_seconds": uptime_seconds,
                "checks": checks,
                "runtimes": local_runtime.into_iter().collect::<Vec<_>>(),
                "node_readiness": local_readiness_row.into_iter().collect::<Vec<_>>(),
                "backends": data.inference_backends,
                "liveness": data.liveness,
            })
        }
        None => json!({
            "status": "unhealthy",
            "ok": false,
            "service": SERVICE_NAME,
            "version": version.version,
            "started_at": state.started_at,
            "uptime_seconds": uptime_seconds,
            "checks": {
                "http": {
                    "status": "ok",
                },
                "graphql": {
                    "status": "unhealthy",
                    "endpoint": state.graphql,
                    "error": error.unwrap_or_else(|| "runtime GraphQL status unavailable".to_string()),
                },
                "runtime": {
                    "status": "unknown",
                    "ready": false,
                    "count": 0,
                },
                "backends": {
                    "status": "unknown",
                    "count": 0,
                },
            },
            "runtimes": [],
            "node_readiness": [],
            "backends": [],
        }),
    }
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;
    use crate::http::liveness::{ActiveRequest, ActiveToolCall, RuntimeLivenessSnapshot};
    use crate::http::prometheus::store::{MetricsBackendRow, MetricsQueryData, MetricsRuntimeRow};
    use gents_protocol::row::{
        AgentReadinessEntry, AgentReadinessState, NodeReadinessProcessState, NodeReadinessRow,
        NodeReadinessSnapshot, NODE_READINESS_FORMAT_VERSION,
    };

    fn state() -> RuntimeHttpState {
        let (activation_runtime, activation_observation) =
            crate::http::router::empty_activation_state();
        RuntimeHttpState::new(crate::http::router::RuntimeHttpStateInner {
            advertised_graphql: None,
            graphql: gents_store::config_client::GraphqlEndpoint::anonymous(
                "http://localhost:9181/api/v0/graphql",
            ),
            p2p_graphql: gents_store::config_client::GraphqlEndpoint::anonymous(
                "http://localhost:9181/api/v0/graphql",
            ),
            node_name: "test-agent".to_string(),
            node_did: "did:test:test".to_string(),
            tool_ceiling: "readwrite".to_string(),
            tool_root: Some("/tmp/work".to_string()),
            tool_root_error: None,
            cli_tools: Vec::new(),
            home: None,
            started_at: "2026-05-13T12:00:00Z".to_string(),
            started_instant: Instant::now(),
            backend_health: None,
            p2p_admission: None,
            p2p_metrics_cache: std::sync::Arc::new(std::sync::Mutex::new(None)),
            store_size: crate::http::prometheus::StoreSizeCache::new(None),
            enrollment_offer_issuer: crate::http::enrollment::empty_issuer_handle(),
            enrollment_decisions: crate::http::enrollment::empty_decision_service_handle(),
            activation_runtime,
            observation_node: Default::default(),
            activation_observation,
            replicated_schema: Default::default(),
            serve_lifecycle: Default::default(),
            document_acp: Default::default(),
            node_identity: None,
            pack_watch_slots: std::sync::Arc::new(nuclei::sync::Semaphore::new(16)),
            session_removal: std::sync::Arc::default(),
            eval_supervisor: std::sync::Arc::new(crate::eval_supervisor::EvalRunSupervisor::new(
                None,
            )),
            recovery_status: Default::default(),
        })
    }

    fn ready_runtime() -> MetricsRuntimeRow {
        MetricsRuntimeRow {
            node_did: "did:test:test".to_string(),
            reconcile_phase: "idle".to_string(),
            last_reconcile_result: "applied".to_string(),
            last_reconcile_completed_at: "2026-05-13T11:59:00Z".to_string(),
        }
    }

    fn ready_readiness() -> NodeReadinessRow {
        NodeReadinessRow {
            node_did: "did:test:test".to_string(),
            snapshot_json: serde_json::to_string(&NodeReadinessSnapshot {
                format_version: NODE_READINESS_FORMAT_VERSION,
                process_state: NodeReadinessProcessState::Ready,
                active_generation: 1,
                router_generation: 1,
                default_agent_did: "default".to_string(),
                agents: vec![AgentReadinessEntry {
                    agent_did: "default".to_string(),
                    state: AgentReadinessState::Ready,
                    reason: None,
                    effective_inference: None,
                }],
                router_failed: false,
            })
            .unwrap(),
            updated_at: "2026-05-13T11:59:30Z".to_string(),
        }
    }

    fn observed_at() -> chrono::DateTime<chrono::Utc> {
        "2026-05-13T12:00:00Z"
            .parse()
            .expect("fixed health observation timestamp must parse")
    }

    fn healthy_backend() -> MetricsBackendRow {
        MetricsBackendRow {
            backend_id: "backend-1".to_string(),
            enabled: true,
            max_concurrent: Some(1),
            max_queue_depth: Some(4),
            probe_status: "healthy".to_string(),
            last_probe: Some("2026-05-13T11:59:30Z".to_string()),
        }
    }

    #[test]
    fn healthz_reports_degraded_when_expired_processing_count_positive() {
        let data = MetricsQueryData {
            node_runtimes: vec![ready_runtime()],
            node_readiness: vec![ready_readiness()],
            inference_backends: vec![healthy_backend()],
            liveness: RuntimeLivenessSnapshot {
                active_request_ids: vec!["req-stuck".to_string()],
                expired_processing_count: 1,
                requests: vec![ActiveRequest {
                    request_id: "req-stuck".to_string(),
                    claimed_at: Some("2026-05-13T11:55:00Z".to_string()),
                    deadline: Some("2026-05-13T11:59:00Z".to_string()),
                    deadline_expired: true,
                    deadline_age_ms: Some(60_000),
                    last_progress_at: None,
                    last_progress_age_ms: None,
                    progress_observation: crate::http::liveness::ProgressObservation::Unavailable,
                    request_hop: 0,
                    caused_by_parent_request_id: None,
                    caused_by_trigger_kind: None,
                }],
                active_tool_calls: vec![ActiveToolCall {
                    request_id: "req-stuck".to_string(),
                    tool_call_id: "tc-1".to_string(),
                    tool_name: "glob".to_string(),
                    started_at: Some("2026-05-13T11:55:30Z".to_string()),
                    deadline_at: Some("2026-05-13T11:58:00Z".to_string()),
                    await_mode: None,
                    running_age_ms: 270_000,
                    deadline_expired: true,
                }],
                active_native_executors_available: true,
                active_native_executors: Vec::new(),
            },
        };

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(
            payload.get("status").and_then(|v| v.as_str()),
            Some("degraded"),
        );
        assert_eq!(
            payload.get("ok").and_then(|v| v.as_bool()),
            Some(true),
            "degraded must keep ok=true so /healthz stays 200 OK"
        );
        let liveness_check = payload
            .pointer("/checks/liveness")
            .expect("checks.liveness must be present");
        assert_eq!(
            liveness_check.get("status").and_then(|v| v.as_str()),
            Some("degraded")
        );
        assert_eq!(
            liveness_check
                .get("expired_processing_count")
                .and_then(|v| v.as_i64()),
            Some(1)
        );
    }

    #[test]
    fn healthz_reports_backend_degraded_from_readiness_not_backend_document() {
        let vetoed_readiness = NodeReadinessRow {
            node_did: "did:test:test".to_string(),
            snapshot_json: serde_json::to_string(&NodeReadinessSnapshot {
                format_version: NODE_READINESS_FORMAT_VERSION,
                process_state: NodeReadinessProcessState::Ready,
                active_generation: 1,
                router_generation: 1,
                default_agent_did: "default".to_string(),
                agents: vec![AgentReadinessEntry {
                    agent_did: "default".to_string(),
                    state: AgentReadinessState::Unavailable,
                    reason: Some(
                        gents_protocol::row::AgentReadinessUnavailableReason::BackendTemporarilyUnavailable,
                    ),
                effective_inference: None,
                    }],
                router_failed: false,
            })
            .unwrap(),
            updated_at: "2026-05-13T11:59:30Z".to_string(),
        };
        let data = MetricsQueryData {
            node_runtimes: vec![ready_runtime()],
            node_readiness: vec![vetoed_readiness],
            inference_backends: vec![healthy_backend()],
            liveness: RuntimeLivenessSnapshot::default(),
        };

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(
            payload
                .pointer("/checks/backends/status")
                .and_then(Value::as_str),
            Some("degraded"),
        );
        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("degraded")
        );
    }

    #[test]
    fn healthz_stays_ok_when_no_expired_processing() {
        let data = MetricsQueryData {
            node_runtimes: vec![ready_runtime()],
            node_readiness: vec![ready_readiness()],
            inference_backends: vec![healthy_backend()],
            liveness: RuntimeLivenessSnapshot::default(),
        };

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(payload.get("status").and_then(|v| v.as_str()), Some("ok"));
    }

    #[test]
    fn healthz_reports_storage_unavailable_over_a_stale_ready_row() {
        let data = healthy_data();
        let ready = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );
        assert_eq!(ready.get("status").and_then(Value::as_str), Some("ok"));

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Unavailable,
        );

        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("unhealthy"),
            "the same ready readiness row must not report health once writes fail"
        );
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(false));
        assert_eq!(
            payload
                .pointer("/checks/runtime/ready")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/checks/storage/status")
                .and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(
            payload
                .pointer("/checks/storage/reason")
                .and_then(Value::as_str),
            Some("storage_unavailable")
        );
        assert_eq!(
            payload
                .pointer("/checks/storage/recovery")
                .and_then(Value::as_str),
            Some(STORAGE_UNAVAILABLE_RECOVERY)
        );
    }

    /// D2 = A: a Ready, aligned row whose router failed is unhealthy, and the
    /// runtime check names why. While ready the check carries no reason.
    #[test]
    fn healthz_reports_a_failed_router_as_unhealthy_with_its_reason() {
        let ready = render_healthz_payload_at(
            &state(),
            Some(&healthy_data()),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );
        assert_eq!(ready.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            ready.pointer("/checks/runtime/reason"),
            None,
            "a ready runtime check carries no reason"
        );

        let mut failed = healthy_data();
        let mut snapshot: NodeReadinessSnapshot =
            serde_json::from_str(&failed.node_readiness[0].snapshot_json).unwrap();
        snapshot.router_failed = true;
        failed.node_readiness[0].snapshot_json = serde_json::to_string(&snapshot).unwrap();
        let payload = render_healthz_payload_at(
            &state(),
            Some(&failed),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(
            payload.get("ok").and_then(Value::as_bool),
            Some(false),
            "ok=false is what makes /healthz answer 503"
        );
        assert_eq!(
            payload
                .pointer("/checks/runtime/ready")
                .and_then(Value::as_bool),
            Some(false)
        );
        assert_eq!(
            payload
                .pointer("/checks/runtime/status")
                .and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(
            payload
                .pointer("/checks/runtime/reason")
                .and_then(Value::as_str),
            Some("router_failed")
        );
        assert_eq!(
            payload
                .pointer("/checks/storage/status")
                .and_then(Value::as_str),
            Some("ok"),
            "a failed router is not a storage fault"
        );
    }

    #[test]
    fn healthz_runtime_reason_names_every_not_ready_cause() {
        let mut missing = healthy_data();
        missing.node_readiness.clear();
        let payload = render_healthz_payload_at(
            &state(),
            Some(&missing),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );
        assert_eq!(
            payload
                .pointer("/checks/runtime/reason")
                .and_then(Value::as_str),
            Some("readiness_missing")
        );

        let payload = render_healthz_payload_at(
            &state(),
            Some(&healthy_data()),
            None,
            observed_at(),
            RuntimeStorageObservation::Unavailable,
        );
        assert_eq!(
            payload
                .pointer("/checks/runtime/reason")
                .and_then(Value::as_str),
            Some("storage_unavailable")
        );
    }

    #[test]
    fn healthz_fails_closed_when_readiness_is_missing_or_malformed() {
        let mut missing = healthy_data();
        missing.node_readiness.clear();
        let payload = render_healthz_payload_at(
            &state(),
            Some(&missing),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );
        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(false));
        assert_eq!(
            payload
                .pointer("/checks/runtime/count")
                .and_then(Value::as_u64),
            Some(0),
            "diagnostic NodeRuntime rows must not create readiness inventory"
        );

        let mut malformed = healthy_data();
        malformed.node_readiness[0].snapshot_json = "{}".to_string();
        let payload = render_healthz_payload_at(
            &state(),
            Some(&malformed),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );
        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(false));
    }

    #[test]
    fn healthz_does_not_require_unchanged_readiness_to_be_rewritten() {
        let mut data = healthy_data();
        data.node_readiness[0].updated_at = "2026-05-13T11:59:00Z".to_string();

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(payload.get("status").and_then(Value::as_str), Some("ok"));
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(true));
    }

    #[test]
    fn readiness_is_runtime_inventory_when_diagnostics_are_absent() {
        let mut data = healthy_data();
        data.node_runtimes.clear();

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(payload.get("status").and_then(Value::as_str), Some("ok"));
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(true));
        assert_eq!(
            payload
                .pointer("/checks/runtime/count")
                .and_then(Value::as_u64),
            Some(1)
        );
        assert_eq!(
            payload
                .get("runtimes")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0),
            "NodeRuntime remains optional diagnostics"
        );
    }

    #[test]
    fn unrelated_ready_agent_cannot_mask_missing_local_readiness() {
        let mut data = healthy_data();
        data.node_runtimes[0].node_did = "did:test:foreign".to_string();
        data.node_readiness[0].node_did = "did:test:foreign".to_string();

        let payload = render_healthz_payload_at(
            &state(),
            Some(&data),
            None,
            observed_at(),
            RuntimeStorageObservation::Writable,
        );

        assert_eq!(
            payload.get("status").and_then(Value::as_str),
            Some("unhealthy")
        );
        assert_eq!(payload.get("ok").and_then(Value::as_bool), Some(false));
        assert_eq!(
            payload
                .pointer("/checks/runtime/count")
                .and_then(Value::as_u64),
            Some(0)
        );
        assert_eq!(
            payload
                .get("runtimes")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
        assert_eq!(
            payload
                .get("node_readiness")
                .and_then(Value::as_array)
                .map(Vec::len),
            Some(0)
        );
    }

    fn healthy_data() -> MetricsQueryData {
        MetricsQueryData {
            node_runtimes: vec![ready_runtime()],
            node_readiness: vec![ready_readiness()],
            inference_backends: vec![healthy_backend()],
            liveness: RuntimeLivenessSnapshot::default(),
        }
    }
}
