use rapidhash::{HashMapExt, RapidHashMap};
use std::sync::{Arc, Mutex};

use defra_node::Node as EmbeddedNode;

use super::client::AdmissionError;
use super::config::BackendAdmissionConfig;
use super::controller::{BackendAdmissionController, CapacityPool, InferenceCallRecord};
use super::permit::AdmissionPermit;
use super::persistence::persist_terminal_call;
use gents_loop::provider_call::admission::AdmissionCallContext;
#[cfg(any(test, feature = "test-fixtures"))]
use gents_loop::provider_call::admission::CallKind;
use gents_store::drop_cleanup::{CleanupTracker, DropCleanup};

#[cfg(test)]
#[path = "registry_contract_tests.rs"]
mod contract_tests;

#[cfg(test)]
pub(super) const TEST_SLOT_CONNECTION: &str = "test-slot-connection";

#[derive(Clone)]
pub struct AdmissionRegistry {
    inner: Arc<AdmissionRegistryInner>,
}

struct AdmissionRegistryInner {
    node: Arc<EmbeddedNode>,
    pools: Arc<super::pools::BackendCallPools>,
    runtime_instance_id: String,
    backends: Mutex<RapidHashMap<String, BackendAdmission>>,
    drop_cleanup: CleanupTracker,
}

struct BackendAdmission {
    pool: Arc<CapacityPool>,
    admitting: Option<Arc<BackendAdmissionController>>,
}

impl AdmissionRegistry {
    pub fn new(node: Arc<EmbeddedNode>) -> Self {
        let pools = super::pools::BackendCallPools::of(&node);
        pools.serve_runtime();
        Self {
            inner: Arc::new(AdmissionRegistryInner {
                pools,
                node,
                runtime_instance_id: uuid::Uuid::new_v4().to_string(),
                backends: Mutex::new(RapidHashMap::new()),
                drop_cleanup: CleanupTracker::new(),
            }),
        }
    }

    /// Resolves once no stream finalizer of this registry still owns a permit
    /// and every terminal row owed by a dropped permit or queued guard is
    /// written. A graceful stop awaits it after joining the tasks that hold
    /// permits and before the runtime exits, within the stop's own deadline
    /// (Lean `InferenceCall.DroppedPermit.a_graceful_stop_keeps_observed_usage`).
    pub async fn drop_cleanup_idle(&self) {
        self.inner.drop_cleanup.idle().await;
    }

    fn backends(&self) -> std::sync::MutexGuard<'_, RapidHashMap<String, BackendAdmission>> {
        self.inner
            .backends
            .lock()
            .expect("AdmissionRegistry state lock poisoned")
    }

    pub fn reconcile(
        &self,
        generation: u64,
        configs: &RapidHashMap<String, BackendAdmissionConfig>,
    ) {
        let node_did = self.inner.node.node_identity_did().unwrap_or_default();
        let pools = &self.inner.pools;
        let mut backends = self.backends();
        for (backend_id, config) in configs {
            if !config.is_available() {
                continue;
            }
            let entry = backends.entry(backend_id.clone()).or_insert_with(|| {
                let pool = CapacityPool::open(config.max_concurrent);
                pools.admit(node_did, backend_id, &pool);
                BackendAdmission {
                    pool,
                    admitting: None,
                }
            });
            if entry
                .admitting
                .as_ref()
                .is_some_and(|current| current.matches(config))
            {
                continue;
            }
            entry.pool.configure(config.max_concurrent);
            tracing::info!(
                backend_id = %backend_id,
                from_generation = entry.admitting.as_ref().map(|current| current.generation),
                to_generation = generation,
                max_concurrent = config.max_concurrent,
                "installed backend admission controller"
            );
            entry.admitting = Some(BackendAdmissionController::new(
                generation,
                config.clone(),
                entry.pool.clone(),
            ));
        }
        for (backend_id, entry) in backends.iter_mut() {
            let available = configs
                .get(backend_id)
                .is_some_and(BackendAdmissionConfig::is_available);
            if !available {
                if let Some(retired) = entry.admitting.take() {
                    tracing::info!(
                        backend_id = %backend_id,
                        generation = retired.generation,
                        "closed backend admission"
                    );
                    entry.pool.close();
                }
            }
        }
        backends.retain(|backend_id, entry| {
            let keep = entry.admitting.is_some() || !entry.pool.is_retired();
            if !keep {
                pools.retire(node_did, backend_id, &entry.pool);
            }
            keep
        });
    }

    #[cfg(any(test, feature = "test-fixtures"))]
    pub async fn acquire_with_connection_and_signer_for_test(
        &self,
        request_id: impl Into<String>,
        backend_id: impl Into<String>,
        agent: &crate::resolved::ResolvedAgent,
        call_kind: CallKind,
        connection: &str,
        signer: Option<gents_store::identity::ManagedAgentSigner>,
    ) -> Result<AdmissionPermit, AdmissionError> {
        let request_id: String = request_id.into();
        let request = gents_protocol::row::AgentRequest {
            doc_id: "doc-test".to_string(),
            node_did: agent.node_did().to_owned(),
            agent_did: agent.agent_did.clone(),
            session_id: "session-test".to_string(),
            ..crate::test_support::agent_request(&request_id)
        };
        let context =
            AdmissionCallContext::for_request(&request, agent.agent_did.clone(), backend_id)
                .for_call(call_kind, 1);
        self.acquire_call_with_signer(
            Some(&context),
            connection,
            None,
            None,
            agent.completion_retry.max_rate_limit_wait(),
            signer,
        )
        .await
    }

    #[cfg(test)]
    pub(super) fn active_for_test(
        &self,
        backend_id: &str,
    ) -> Option<Arc<BackendAdmissionController>> {
        self.backends()
            .get(backend_id)
            .and_then(|entry| entry.admitting.clone())
    }

    #[cfg(test)]
    pub(super) fn pool_for_test(&self, backend_id: &str) -> Option<Arc<CapacityPool>> {
        self.backends()
            .get(backend_id)
            .map(|entry| entry.pool.clone())
    }

    pub(super) async fn acquire_call_with_signer(
        &self,
        context: Option<&AdmissionCallContext>,
        connection: &str,
        model_name: Option<&str>,
        profile_id: Option<&str>,
        max_rate_limit_wait: std::time::Duration,
        agent_signer: Option<gents_store::identity::ManagedAgentSigner>,
    ) -> Result<AdmissionPermit, AdmissionError> {
        let context =
            context.ok_or_else(|| AdmissionError("missing inference admission context".into()))?;
        if let Some(signer) = &agent_signer {
            if signer.did() != context.agent_did() || signer.node_did() != context.node_did() {
                return Err(AdmissionError(
                    "inference call differs from managed Agent signer".into(),
                ));
            }
        } else {
            return Err(AdmissionError(
                "inference call requires a managed Agent signer".into(),
            ));
        }
        let active = gents_store::identity::agent_dispatch_tenant_active(
            &self.inner.node,
            context.node_did(),
            context.agent_did(),
        )
        .await
        .map_err(|error| {
            AdmissionError(format!(
                "failed to verify active tenant for agent {}: {error}",
                context.agent_did()
            ))
        })?;
        if !active {
            return Err(AdmissionError(format!(
                "TenantSuspended: agent {} belongs to a suspended or unregistered tenant",
                context.agent_did()
            )));
        }
        let cancel_observer = context.inference_token().cloned();
        let terminal_failure_observer = context.terminal_failure_reason().cloned();
        let pending = super::client::next_call(
            context,
            &self.inner.runtime_instance_id,
            model_name,
            profile_id,
            max_rate_limit_wait,
            agent_signer,
        );
        if pending.backend_id.trim().is_empty() {
            return Err(AdmissionError(format!(
                "agent {} has no backend binding",
                pending.agent_did
            )));
        }
        if self
            .inner
            .node
            .get_collection("Tenant")
            .ok()
            .flatten()
            .is_some()
            && self
                .inner
                .node
                .get_collection("Agent")
                .ok()
                .flatten()
                .is_some()
        {
            let tier = gents_store::identity::resolve_agent_tier(
                &self.inner.node,
                context.node_did(),
                context.agent_did(),
            )
            .await
            .map_err(|error| {
                AdmissionError(format!(
                    "failed to verify agent tier for {}: {error}",
                    context.agent_did()
                ))
            })?;
            if tier.is_tenant_bounded() {
                let runtime_did = identity::Did::new(context.node_did()).map_err(|error| {
                    AdmissionError(format!("invalid node DID {}: {error}", context.node_did()))
                })?;
                let runtime_access = gents_store::config_client::ConfigAccess::local_as(
                    Arc::clone(&self.inner.node),
                    runtime_did,
                );
                let node_query = format!(
                    r#"{{ Node(filter: {{ node_did: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(context.node_did()),
                );
                let node_resp = runtime_access.execute(&node_query).await.map_err(|error| {
                    AdmissionError(format!(
                        "failed to resolve node {} for shared backend use check: {error}",
                        context.node_did()
                    ))
                })?;
                let node_rows =
                    gents_protocol::graphql::graphql_rows_from_response(&node_resp, "Node");
                let node_doc_id = match node_rows.as_slice() {
                    [row] => row
                        .get("_docID")
                        .and_then(serde_json::Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned),
                    _ => None,
                };
                let Some(node_doc_id) = node_doc_id else {
                    return Err(AdmissionError(format!(
                        "SharedBackendDenied: node {} is unavailable for backend {} check",
                        context.node_did(),
                        pending.backend_id
                    )));
                };
                let backend_query = format!(
                    r#"{{ InferenceBackendMetadata(filter: {{ _nodeID: {{ _eq: "{}" }}, node_did: {{ _eq: "{}" }}, backend_id: {{ _eq: "{}" }} }}, limit: 2) {{ _docID }} }}"#,
                    gents_store::graphql::escape_graphql_string(&node_doc_id),
                    gents_store::graphql::escape_graphql_string(context.node_did()),
                    gents_store::graphql::escape_graphql_string(&pending.backend_id),
                );
                let backend_resp =
                    runtime_access
                        .execute(&backend_query)
                        .await
                        .map_err(|error| {
                            AdmissionError(format!(
                                "failed to resolve backend {} for shared use check: {error}",
                                pending.backend_id
                            ))
                        })?;
                let backend_rows = gents_protocol::graphql::graphql_rows_from_response(
                    &backend_resp,
                    "InferenceBackendMetadata",
                );
                let backend_doc_id = match backend_rows.as_slice() {
                    [row] => row
                        .get("_docID")
                        .and_then(serde_json::Value::as_str)
                        .filter(|id| !id.is_empty())
                        .map(str::to_owned),
                    _ => None,
                };
                let Some(backend_doc_id) = backend_doc_id else {
                    return Err(AdmissionError(format!(
                        "SharedBackendDenied: backend {} not found for tenant agent {}",
                        pending.backend_id,
                        context.agent_did()
                    )));
                };
                let allowed = gents_store::identity::actor_holds_shared_backend_use(
                    &self.inner.node,
                    context.node_did(),
                    &backend_doc_id,
                    context.agent_did(),
                )
                .await
                .map_err(|error| {
                    AdmissionError(format!(
                        "failed to verify shared backend use for {}: {error}",
                        context.agent_did()
                    ))
                })?;
                if !allowed {
                    return Err(AdmissionError(format!(
                        "SharedBackendDenied: tenant agent {} lacks ACP shared_inference_backends#use on backend {}",
                        context.agent_did(),
                        pending.backend_id
                    )));
                }
            }
        }

        let controller = self
            .backends()
            .get(&pending.backend_id)
            .and_then(|entry| entry.admitting.clone());

        match controller {
            Some(controller) => {
                controller
                    .acquire(
                        self.inner.node.clone(),
                        pending,
                        connection,
                        DropCleanup::tracked_for_node(&self.inner.node, &self.inner.drop_cleanup),
                        cancel_observer,
                        terminal_failure_observer,
                    )
                    .await
            }
            None => {
                let backend_id = pending.backend_id.clone();
                let call = InferenceCallRecord::without_controller(pending);
                if let Err(error) = persist_terminal_call(
                    self.inner.node.clone(),
                    call,
                    "cancelled",
                    Some("BackendGone"),
                    None,
                )
                .await
                {
                    tracing::warn!(error = %error, "failed to persist backend-gone inference call");
                }
                Err(AdmissionError(format!(
                    "BackendGone: backend admission controller is not active for backend {backend_id}; it is not configured or not available"
                )))
            }
        }
    }
}

/// A pool outlives its backend's incarnations while it holds permits; once
/// admission closes and its last permit releases it is pruned, so a mark read
/// later can be smaller than an earlier one, and only growth is progress.
impl crate::backends::health::AdmittedCallProgress for AdmissionRegistry {
    fn progress_mark(&self, backend_id: &str) -> u64 {
        self.backends()
            .get(backend_id)
            .map_or(0, |entry| entry.pool.progress_mark())
    }
}
