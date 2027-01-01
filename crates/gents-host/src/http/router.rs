use gents_store::config_client::GraphqlEndpoint;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::{
    extract::State,
    http::StatusCode,
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use nuclei::sync::{watch, OnceCell};
use serde_json::json;

use crate::http::enrollment::{EnrollmentDecisionServiceHandle, EnrollmentOfferIssuerHandle};
use crate::http::prometheus::{p2p::P2pMetricsSnapshot, StoreSizeCache};
use crate::http::version::version_response;
use accounts::{
    account_usage_read_handler, enrollment_decision_handler, enrollment_pending_handler,
    enrollment_request_handler,
};
use gents_service::state::P2pAdmissionState;
use metrics::{healthz_handler, metrics_handler};
use status::status_route;
pub use status::{
    BACKEND_PROBES_STATUS_FIELD, NATIVE_EXECUTORS_STATUS_FIELD, RECOVERY_STATUS_FIELD,
};
use views::{fleet_handler, fleet_slots_handler, mcp_pool_handler, self_handler, sessions_handler};

mod accounts;
mod metrics;
mod status;
mod views;

#[cfg_attr(test, derive(Clone))]
pub struct RuntimeHttpStateInner {
    /// Address-only endpoint for public connection metadata.
    pub graphql: GraphqlEndpoint,
    /// Served principal; the node's P2P access control admits only it.
    pub p2p_graphql: GraphqlEndpoint,
    /// The routable GraphQL URL `--advertise-graphql-url` names, the one other
    /// devices reach this node at when it differs from the listener.
    pub advertised_graphql: Option<String>,
    pub node_name: String,
    pub node_did: String,
    pub tool_ceiling: String,
    pub tool_root: Option<String>,
    pub tool_root_error: Option<String>,
    pub cli_tools: Vec<String>,
    pub home: Option<String>,
    pub started_at: String,
    pub started_instant: Instant,
    pub backend_health: Option<gents_inference::backends::health::BackendHealthMap>,
    pub p2p_admission: Option<P2pAdmissionState>,
    pub p2p_metrics_cache: Arc<Mutex<Option<P2pMetricsSnapshot>>>,
    pub store_size: Arc<StoreSizeCache>,
    pub enrollment_offer_issuer: EnrollmentOfferIssuerHandle,
    pub enrollment_decisions: EnrollmentDecisionServiceHandle,
    pub activation_runtime: Arc<OnceCell<gents::Gents>>,
    pub observation_node: Arc<OnceCell<Arc<gents::defra_node::Node>>>,
    pub activation_observation: watch::Receiver<RuntimeActivationObservation>,
    pub replicated_schema: Arc<OnceCell<gents_protocol::peer_schema::ReplicatedSchema>>,
    pub serve_lifecycle: ServeLifecycleHandle,
    pub document_acp: gents_store::local::document_acp::DocumentAcp,
    /// The home's node key, which signs its status before the runtime that
    /// holds it too has started.
    pub node_identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    pub pack_watch_slots: Arc<nuclei::sync::Semaphore>,
    /// Held for one whole session removal.
    pub session_removal: Arc<nuclei::sync::Mutex<()>>,
    pub eval_supervisor: Arc<crate::eval_supervisor::EvalRunSupervisor>,
    pub recovery_status: Arc<std::sync::RwLock<Option<RecoveryRuntimeStatus>>>,
}

/// Runtime recovery posture and fencing summary reported under `/status`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct RecoveryRuntimeStatus {
    pub posture: gents_service::boot_sentinel::BootPosture,
    pub in_recovery_mode: bool,
    pub fenced_subsystems: Vec<String>,
    pub allow_p2p_in_recovery: bool,
    pub unclean_streak: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_bundle: Option<gents_service::boot_sentinel::RecoveryBundleMetadata>,
}

#[derive(Clone)]
pub struct RuntimeHttpState(Arc<RuntimeHttpStateInner>);

impl std::ops::Deref for RuntimeHttpState {
    type Target = RuntimeHttpStateInner;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl RuntimeHttpState {
    pub fn new(inner: RuntimeHttpStateInner) -> Self {
        Self(Arc::new(inner))
    }

    #[cfg(test)]
    pub(crate) fn inner_mut(&mut self) -> &mut RuntimeHttpStateInner {
        Arc::make_mut(&mut self.0)
    }

    pub(crate) fn storage_observation(
        &self,
    ) -> gents_protocol::node_readiness::RuntimeStorageObservation {
        self.activation_runtime
            .get()
            .map(|runtime| runtime.storage_fault().observation())
            .unwrap_or_default()
    }

    pub(crate) fn observation_node(&self) -> Option<&Arc<gents::defra_node::Node>> {
        self.activation_runtime
            .get()
            .map(|runtime| runtime.observation_node())
            .or_else(|| self.observation_node.get())
    }

    pub fn set_recovery_status(&self, status: RecoveryRuntimeStatus) {
        let mut guard = self
            .recovery_status
            .write()
            .unwrap_or_else(|e| e.into_inner());
        *guard = Some(status);
    }

    pub fn update_recovery_latest_bundle(
        &self,
        latest_bundle: Option<gents_service::boot_sentinel::RecoveryBundleMetadata>,
    ) {
        let mut guard = self
            .recovery_status
            .write()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(status) = guard.as_mut() {
            status.latest_bundle = latest_bundle;
        }
    }

    pub fn recovery_status(&self) -> Option<RecoveryRuntimeStatus> {
        self.recovery_status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn is_in_recovery_mode(&self) -> bool {
        self.recovery_status
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|status| status.in_recovery_mode)
    }
}

/// Ready only after serve writes `runtime.json` for this process; never
/// returns to starting.
#[derive(Clone, Debug, Default)]
pub struct ServeLifecycleHandle(Arc<std::sync::OnceLock<()>>);

impl ServeLifecycleHandle {
    pub fn mark_ready(&self) {
        let _ = self.0.set(());
    }

    pub fn current(&self) -> gents_protocol::serve_lifecycle::ServeLifecycle {
        if self.0.get().is_some() {
            gents_protocol::serve_lifecycle::ServeLifecycle::Ready
        } else {
            gents_protocol::serve_lifecycle::ServeLifecycle::Starting
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct RuntimeActivationObservation {
    pub event: Option<(u64, String, Result<(), String>)>,
    pub router: Option<(u64, String)>,
}

impl RuntimeActivationObservation {
    pub fn successful_for(&self, generation: u64, fingerprint: &str) -> bool {
        self.event
            .as_ref()
            .is_some_and(|(event_generation, event_fingerprint, result)| {
                *event_generation == generation
                    && event_fingerprint == fingerprint
                    && result.is_ok()
            })
            && self
                .router
                .as_ref()
                .is_some_and(|(router_generation, router_fingerprint)| {
                    *router_generation == generation && router_fingerprint == fingerprint
                })
    }
}

#[cfg(test)]
pub fn empty_activation_state() -> (
    Arc<OnceCell<gents::Gents>>,
    watch::Receiver<RuntimeActivationObservation>,
) {
    let (sender, receiver) = watch::channel(RuntimeActivationObservation::default());
    drop(sender);
    (Arc::new(OnceCell::new()), receiver)
}

pub struct RouterIdentity {
    pub graphql: String,
    pub advertised_graphql: Option<String>,
    pub p2p_graphql: GraphqlEndpoint,
    pub node_name: String,
    pub node_did: String,
    pub node_identity: Option<Arc<dyn gents_store::identity::NodeIdentity>>,
    pub document_acp: gents_store::local::document_acp::DocumentAcp,
}

pub struct ToolSurface {
    pub tool_ceiling: String,
    pub tool_root: Result<Option<String>, String>,
    pub cli_tools: Vec<String>,
    pub home: Option<String>,
    pub store_dir: Option<std::path::PathBuf>,
    pub mcp: Option<crate::http::mcp_server::McpServiceOptions>,
}

pub struct EnrollmentHandles {
    pub offer_issuer: EnrollmentOfferIssuerHandle,
    pub decisions: EnrollmentDecisionServiceHandle,
    pub p2p_admission: Option<P2pAdmissionState>,
}

pub struct RuntimeActivation {
    pub runtime: Arc<OnceCell<gents::Gents>>,
    pub observation: watch::Receiver<RuntimeActivationObservation>,
    pub replicated_schema: Arc<OnceCell<gents_protocol::peer_schema::ReplicatedSchema>>,
    pub serve_lifecycle: ServeLifecycleHandle,
}

pub fn runtime_contract_router(
    identity: RouterIdentity,
    tools: ToolSurface,
    enrollment: EnrollmentHandles,
    activation: RuntimeActivation,
    backend_health: Option<gents_inference::backends::health::BackendHealthMap>,
    pack_watch_limit: u32,
) -> RuntimeRouters {
    let RouterIdentity {
        graphql,
        advertised_graphql,
        p2p_graphql,
        node_name,
        node_did,
        node_identity,
        document_acp,
    } = identity;
    let ToolSurface {
        tool_ceiling,
        tool_root,
        cli_tools,
        home,
        store_dir,
        mcp,
    } = tools;
    let EnrollmentHandles {
        offer_issuer: enrollment_offer_issuer,
        decisions: enrollment_decisions,
        p2p_admission,
    } = enrollment;
    let RuntimeActivation {
        runtime: activation_runtime,
        observation: activation_observation,
        replicated_schema,
        serve_lifecycle,
    } = activation;
    let operator_did = node_did.clone();
    let graphql_for_mcp = graphql.clone();
    let eval_runs_dir = home.as_deref().map(|dir| {
        std::path::PathBuf::from(dir)
            .join(gents_store::local::home::EVAL_DIR_NAME)
            .join("runs")
    });
    let state = RuntimeHttpState::new(RuntimeHttpStateInner {
        p2p_graphql,
        advertised_graphql,
        graphql: GraphqlEndpoint::anonymous(graphql),
        node_name,
        node_did,
        tool_ceiling,
        tool_root_error: tool_root.as_ref().err().cloned(),
        tool_root: tool_root.ok().flatten(),
        cli_tools,
        home,
        started_at: chrono::Utc::now().to_rfc3339(),
        started_instant: Instant::now(),
        backend_health,
        p2p_admission,
        p2p_metrics_cache: Arc::new(Mutex::new(None)),
        store_size: StoreSizeCache::new(store_dir),
        enrollment_offer_issuer,
        enrollment_decisions,
        activation_runtime,
        observation_node: Arc::new(OnceCell::new()),
        activation_observation,
        replicated_schema,
        serve_lifecycle,
        document_acp,
        node_identity,
        pack_watch_slots: Arc::new(nuclei::sync::Semaphore::new(pack_watch_limit as usize)),
        session_removal: Arc::default(),
        eval_supervisor: Arc::new(crate::eval_supervisor::EvalRunSupervisor::new(
            eval_runs_dir,
        )),
        recovery_status: Arc::default(),
    });

    let operator_routes = Router::new()
        .route("/metrics", get(metrics_handler))
        .route("/healthz", get(healthz_handler))
        .route("/activation", get(activation_handler))
        .route("/self", get(self_handler))
        .route("/sessions", get(sessions_handler))
        .route("/fleet", get(fleet_handler))
        .route("/mcp/pool", get(mcp_pool_handler))
        .route(
            "/identity/decide",
            post(crate::http::identity_decide::identity_decide_handler),
        )
        .route_layer(middleware::from_fn_with_state(
            operator_did,
            super::access::require_operator,
        ));
    let mut router = Router::new()
        .route(
            "/packs/install/session",
            get(crate::http::pack_install::session::install_session),
        )
        .route("/packs/ux/watch", post(crate::http::pack_watch::watch))
        .route("/version", get(version_handler))
        .route(
            gents_pack::pack::plugin_wire::PLUGIN_RECORD_PATH,
            get(crate::http::pack_record::plugin_record),
        )
        .route(
            crate::http::pack_release::PATH,
            post(crate::http::pack_release::release_handler),
        )
        .route(
            gents_protocol::agent_identity::AGENT_IDENTITY_PATH,
            post(crate::http::agent_identity::provision),
        )
        .route(
            gents_protocol::agent_identity::AGENT_ADMISSION_PATH,
            post(crate::http::agent_identity::admission),
        )
        .route(
            gents_protocol::goal_control::APPLY_GOAL_CONTROL_PATH,
            post(crate::http::goal_control::apply),
        )
        .route(
            gents_protocol::operations::session::SESSION_ACCESS_GRANT_PATH,
            post(crate::http::session_access::grant),
        )
        .route(
            gents_protocol::operations::session::SESSION_ACCESS_REVOKE_PATH,
            post(crate::http::session_access::revoke),
        )
        .route(
            gents_protocol::operations::session::SESSION_REMOVAL_PATH,
            post(crate::http::session_removal::remove),
        )
        .route(
            gents_protocol::client_access::REQUEST_PATH,
            post(crate::http::client_access::request),
        )
        .route(
            gents_protocol::client_access::DECIDE_PATH,
            post(crate::http::client_access::decide),
        )
        .route(
            gents_protocol::runtime_invite::RUNTIME_INVITE_PATH,
            post(crate::http::client_access::invite),
        )
        .route("/status", get(status_route))
        .route(
            gents_protocol::owed_settlement::OWED_SETTLEMENT_PATH,
            post(crate::http::owed_settlement::settle),
        )
        .route(
            gents_protocol::owed_settlement::OWED_REMOVALS_PATH,
            post(crate::http::owed_settlement::removals),
        )
        .route(
            gents_protocol::owed_settlement::OWED_AWAIT_PATH,
            post(crate::http::owed_settlement::await_owed),
        )
        .route("/fleet/slots", get(fleet_slots_handler))
        .route(
            gents_protocol::serve_lifecycle::control::RUNTIME_CONTROL_PATH,
            post(crate::http::runtime_control::runtime_control_handler),
        )
        .route(
            gents_protocol::operations::p2p::PEER_REGISTRY_REGISTER_PATH,
            post(crate::http::p2p_registry::register)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            gents_protocol::operations::p2p::PEER_REGISTRY_DEREGISTER_PATH,
            post(crate::http::p2p_registry::deregister)
                .layer(axum::extract::DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            gents_inference::inference_observation::INFERENCE_ACTIVITY_PATH,
            post(crate::http::inference_activity::read),
        )
        .route(
            crate::http::inference_activity::BACKEND_DISCOVERY_PATH,
            post(crate::http::inference_activity::discover_backend),
        )
        .route("/enrollment/decisions", post(enrollment_decision_handler))
        .route("/enrollment/pending", post(enrollment_pending_handler))
        .route("/enrollment/request", post(enrollment_request_handler))
        .route("/accounts/usage/read", post(account_usage_read_handler))
        .route(
            gents_observe::client_inference::INFERENCE_SETTINGS_PATH,
            get(crate::http::inference::inference_settings_handler),
        )
        .route(
            gents_protocol::file_inventory::FILE_INVENTORY_OPERATOR_PATH,
            post(crate::http::file_inventory::operator_inventory_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_CATALOG_PATH,
            get(crate::http::eval::catalog_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_CASE_DETAIL_PATH,
            get(crate::http::eval::case_detail_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_LAUNCH_PATH,
            post(crate::http::eval::launch_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_LAUNCH_BATCH_PATH,
            post(crate::http::eval::launch_batch_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_CANCEL_PATH,
            post(crate::http::eval::cancel_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_RUNS_PATH,
            get(crate::http::eval::runs_list_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_RUN_DETAIL_PATH,
            get(crate::http::eval::run_detail_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_RUN_STREAM_PATH,
            get(crate::http::eval::run_stream_handler),
        )
        .route(
            gents_protocol::operations::eval::EVAL_TRIAL_DETAIL_PATH,
            get(crate::http::eval::trial_detail_handler),
        )
        .merge(operator_routes);

    #[cfg(feature = "vera")]
    {
        use super::account_recovery;
        router = router.route(
            account_recovery::PATH,
            get(account_recovery::proposal)
                .post(account_recovery::recover)
                .layer(axum::extract::DefaultBodyLimit::max(4096)),
        );
    }

    if let Some(options) = mcp {
        router = router.nest_service(
            "/mcp",
            crate::http::mcp_server::defra_query_mcp_service(graphql_for_mcp, options),
        );
    }

    RuntimeRouters {
        contract: router.with_state(state.clone()),
        scrape_state: state,
    }
}

/// The runtime API and the state a dedicated metrics listener serves from.
/// The scrape state is never routed on the runtime API listener.
pub struct RuntimeRouters {
    pub contract: Router,
    pub scrape_state: RuntimeHttpState,
}

/// Serves only the exposition; operator routes stay on the runtime API.
pub fn metrics_scrape_router(state: RuntimeHttpState) -> Router {
    Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(state)
}

async fn activation_handler(State(state): State<RuntimeHttpState>) -> Response {
    match nuclei::time::timeout(Duration::from_secs(30), wait_for_activation(state)).await {
        Ok(response) => response,
        Err(_) => (
            StatusCode::GATEWAY_TIMEOUT,
            axum::Json(json!({"error":"runtime did not activate the exact desired configuration"})),
        )
            .into_response(),
    }
}

async fn wait_for_activation(state: RuntimeHttpState) -> Response {
    let Some(runtime) = state.activation_runtime.get() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            axum::Json(json!({"error":"runtime activation probe is not ready"})),
        )
            .into_response();
    };
    let mut observed = state.activation_observation.clone();
    loop {
        drop(observed.borrow_and_update());
        let expected = match runtime.document_runtime_configuration_fingerprint().await {
            Ok(value) => value,
            Err(error) => return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(
                    json!({"error":format!("resolving desired runtime configuration: {error:#}")}),
                ),
            )
                .into_response(),
        };
        let current = observed.borrow().clone();
        if let Some((generation, fingerprint, result)) = current
            .event
            .as_ref()
            .filter(|(_, fingerprint, _)| fingerprint == &expected)
        {
            if let Err(error) = result {
                return (StatusCode::CONFLICT, axum::Json(json!({"error":"event-source activation failed", "generation":generation, "fingerprint":fingerprint, "detail":error}))).into_response();
            }
            if current.successful_for(*generation, fingerprint) {
                let readiness = match crate::readiness::load_live_node_readiness(
                    &state.p2p_graphql,
                    &state.node_did,
                )
                .await
                {
                    Ok(Some(row)) => {
                        gents_protocol::row::decode_node_readiness_snapshot(&row, &state.node_did)
                            .ok()
                    }
                    Ok(None) | Err(_) => None,
                };
                if !activated_generation_is_ready(readiness.as_ref(), *generation) {
                    return (
                        StatusCode::SERVICE_UNAVAILABLE,
                        axum::Json(json!({"error":"runtime readiness is not current for activated generation"})),
                    )
                        .into_response();
                }
                // Re-resolve after observing the acknowledgement: a concurrent
                // writer must never receive a fence for its predecessor.
                match runtime.document_runtime_configuration_fingerprint().await {
                    Ok(actual) if actual == expected => return (StatusCode::OK, axum::Json(json!({"generation":generation,"fingerprint":fingerprint}))).into_response(),
                    Ok(_) => continue,
                    Err(error) => return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(json!({"error":format!("resolving desired runtime configuration: {error:#}")}))).into_response(),
                }
            }
        }
        if observed.changed().await.is_err() {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                axum::Json(json!({"error":"runtime activation observer stopped"})),
            )
                .into_response();
        }
    }
}

/// Whether the published readiness admits work for the activated
/// `generation`, so the activation fence may be handed out. A router that
/// failed terminally admits no work until the process restarts.
fn activated_generation_is_ready(
    readiness: Option<&gents_protocol::row::NodeReadinessSnapshot>,
    generation: u64,
) -> bool {
    readiness.is_some_and(|snapshot| {
        !snapshot.router_failed
            && snapshot.process_state.accepts_work()
            && snapshot.active_generation == generation
            && snapshot.router_generation == generation
    })
}

async fn version_handler() -> impl IntoResponse {
    axum::Json(version_response())
}

#[cfg(test)]
pub(crate) mod tests;
