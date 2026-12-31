pub mod child_process;
pub mod eligibility;
pub mod in_process;
pub mod oracle;
pub mod pooled;
pub mod topology;
pub mod wave;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::BoxFuture;
use gents_store::config_client::{ClientSigningCapability, ConfigAccess, GraphqlEndpoint};
use gents_store::identity::NodeIdentity;
use gents_store::local::document_acp::DocumentAcp;
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::files::write_json_atomically;
use super::{Isolation, EMBEDDED_TRIAL_CEILING};

pub use self::child_process::{
    prepare_home_for_server, prepare_home_for_server_with_mount_paths, ChildBashMode,
    ChildProcessConfig, ChildProcessNodeControl, ContainerSpec,
};
pub use self::eligibility::{
    classify_case, resolve_scope, DedicatedReason, EligibilityContext, EligibilityDecision,
    PooledWorkload, ResolvedScope, ScopeSelection,
};
pub use self::in_process::{InProcessNodeControl, InProcessNodeSpec};
pub use self::oracle::AfterWaveIsolationOracle;
pub use self::pooled::{
    CrossTenantLeak, LeasedTenant, PooledProvenance, PooledServerGeneration,
    PooledTenantProvisioner, PooledWaveSpec, SharedWaveServer, WaveBootstrapContext,
    WaveIsolationOracle, WaveOracleReport,
};
pub use self::wave::{
    allocate_waves, allocate_waves_with_budget, allocate_waves_with_cap,
    canonical_backend_compatibility_key, estimate_case_agent_weight, extract_conflict_surface,
    extract_conflict_surface_from_spec, ConflictKey, ConflictSurface, Wave, WaveAttempt,
    WaveDensityBudget, WavePlan,
};

pub const STAGE_BINDINGS_FILE: &str = "stage_bindings.json";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeTopology {
    #[default]
    Single,
    Cluster(usize),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scope {
    #[default]
    Dedicated,
    Pooled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Placement {
    pub nodes: NodeTopology,
    pub scope: Scope,
}

impl Placement {
    pub const fn dedicated_single() -> Self {
        Self {
            nodes: NodeTopology::Single,
            scope: Scope::Dedicated,
        }
    }

    pub const fn dedicated_cluster(nodes: usize) -> Self {
        Self {
            nodes: NodeTopology::Cluster(nodes),
            scope: Scope::Dedicated,
        }
    }

    pub const fn pooled_single() -> Self {
        Self {
            nodes: NodeTopology::Single,
            scope: Scope::Pooled,
        }
    }

    pub fn validate(self) -> Result<(), ClusterError> {
        if let NodeTopology::Cluster(count) = self.nodes {
            if count < 2 {
                return Err(ClusterError::InvalidClusterSize(count));
            }
            if self.scope == Scope::Pooled {
                return Err(ClusterError::MultiNodePooledNotYetSupported);
            }
        }
        Ok(())
    }

    pub const fn node_count(self) -> usize {
        match self.nodes {
            NodeTopology::Single => 1,
            NodeTopology::Cluster(count) => count,
        }
    }
}

/// Which node(s) of an [`EvalCluster`] a stage or capture targets.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NodeTarget {
    #[default]
    Primary,
    Index(usize),
    All,
}

#[derive(Debug, Error)]
pub enum ClusterError {
    #[error("multi-node pooled placement is not yet enabled")]
    MultiNodePooledNotYetSupported,
    #[error("pooled placement requires a multi-tenant provisioner on the executor")]
    PooledProvisionerUnavailable,
    #[error("case {case_id:?} is ineligible for pooled placement: {}", reasons.join("; "))]
    IneligibleForPooled {
        case_id: String,
        reasons: Vec<String>,
    },
    #[error(
        "after-wave cross-tenant isolation oracle detected {leak_count} leak(s) on server {server_id} wave {wave_id} (co_tenants={co_tenants:?}): {detail}"
    )]
    CrossTenantLeak {
        server_id: String,
        wave_id: String,
        co_tenants: Vec<String>,
        leak_count: usize,
        detail: String,
    },
    #[error(
        "a case of {node_count} peered nodes runs only as gents child processes; run it with the child-process executor"
    )]
    MultiNodeNeedsChildProcesses { node_count: usize },
    #[error(
        "a case of {node_count} peered nodes cannot run contained: a --network none child reaches no peer; run it uncontained"
    )]
    MultiNodeContained { node_count: usize },
    #[error("cluster topology requires at least 2 nodes, got {0}")]
    InvalidClusterSize(usize),
    #[error("in-process cluster of {requested} nodes exceeds EMBEDDED_TRIAL_CEILING ({ceiling})")]
    InProcessNodeLimitExceeded { requested: usize, ceiling: usize },
    #[error("node index {index} out of range for cluster of {count} nodes")]
    NodeIndexOutOfRange { index: usize, count: usize },
    #[error(
        "stage target NodeTarget::All is only valid for captures, not single-node stage submission"
    )]
    AllTargetUnsupportedForSubmission,
    #[error("spawning runtime server for {home}: {source}")]
    Spawn {
        home: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("runtime server for {home} exited before readiness: {detail}")]
    PrematureExit { home: PathBuf, detail: String },
    #[error("runtime server for {home} did not become ready: {detail}")]
    Readiness { home: PathBuf, detail: String },
    #[error("node {node_did} event sources did not become ready: {detail}")]
    EventSources { node_did: String, detail: String },
    #[error("pooled tenant provisioning failed for trial {trial_id}: {detail}")]
    TenantProvisionFailed { trial_id: String, detail: String },
    #[error("node {node_did} control operation failed: {detail}")]
    Control { node_did: String, detail: String },
    #[error("node authentication failed: {detail}")]
    Authentication { detail: String },
    #[error("node control I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// If `error` carries a [`ClusterError::TenantProvisionFailed`] in its error
/// chain, returns the offending `trial_id` so a multi-run batch can fail only
/// that tenant's run and replan unaffected sibling runs.
pub fn tenant_provision_failure(error: &anyhow::Error) -> Option<&str> {
    gents_protocol::error_chain::find_map_source(error.as_ref(), |cause| {
        cause
            .downcast_ref::<ClusterError>()
            .and_then(|err| match err {
                ClusterError::TenantProvisionFailed { trial_id, .. } => Some(trial_id.as_str()),
                _ => None,
            })
    })
}

/// Concurrent trials permitted when each trial acquires `nodes_per_trial` nodes.
/// In-process isolation budgets by node count against [`EMBEDDED_TRIAL_CEILING`].
pub fn trial_ceiling_for_nodes(
    requested: usize,
    isolation: Isolation,
    nodes_per_trial: usize,
) -> usize {
    let nodes = nodes_per_trial.max(1);
    match isolation {
        Isolation::Embedded | Isolation::Contained => {
            let max_trials = (EMBEDDED_TRIAL_CEILING / nodes).max(1);
            requested.clamp(1, max_trials)
        }
        Isolation::Process => requested.max(1),
    }
}

/// Fault-injection and lifecycle control for one node in an [`EvalCluster`].
pub trait NodeControl: Send + Sync {
    /// Current GraphQL endpoint URL (may change across restarts on an ephemeral port).
    fn graphql_url(&self) -> String;

    /// Node DID identity (stable across restarts of the same home).
    fn node_did(&self) -> &str;

    /// PINC peer ID when P2P is enabled on this node.
    fn p2p_peer_id(&self) -> Option<String> {
        None
    }

    /// PINC listen addresses reported by this node when P2P is enabled.
    fn p2p_listen_addresses(&self) -> Vec<String> {
        Vec::new()
    }

    /// OS process ID when backed by a child process.
    fn pid(&self) -> Option<u32> {
        None
    }

    fn database_ms(&self) -> Option<u64> {
        None
    }

    /// Where the node decides document access.
    fn document_acp(&self) -> DocumentAcp {
        DocumentAcp::Local
    }

    /// Whether the node runtime is currently live.
    fn is_running(&self) -> bool;

    /// Resolves once the node runtime has exited (gracefully or via crash/SIGKILL).
    fn wait_exited<'a>(&'a self) -> BoxFuture<'a, ()>;

    /// Resolves once the node's event sources have reconciled at least one generation.
    fn wait_event_sources_ready<'a>(
        &'a self,
        timeout: Duration,
    ) -> BoxFuture<'a, Result<(), ClusterError>>;

    /// Force-terminates the node (`SIGKILL` for child processes; task abort + close in-process),
    /// retaining its store and DID identity on disk for [`Self::restart`].
    fn kill<'a>(&'a self) -> BoxFuture<'a, Result<(), ClusterError>>;

    /// Restarts a killed or stopped node on its retained home, returning its new GraphQL URL.
    fn restart<'a>(&'a self) -> BoxFuture<'a, Result<String, ClusterError>>;

    /// Gracefully shuts down the node and reaps its resources.
    fn shutdown<'a>(&'a self) -> BoxFuture<'a, Result<(), ClusterError>>;
}

/// One node in an [`EvalCluster`], pairing its endpoint with its [`NodeControl`].
pub struct NodeHandle {
    did: String,
    endpoint: Mutex<GraphqlEndpoint>,
    control: Box<dyn NodeControl>,
}

impl NodeHandle {
    pub fn new(endpoint: GraphqlEndpoint, control: Box<dyn NodeControl>) -> Self {
        let did = control.node_did().to_owned();
        Self {
            did,
            endpoint: Mutex::new(endpoint),
            control,
        }
    }

    pub fn did(&self) -> &str {
        &self.did
    }

    pub fn endpoint(&self) -> GraphqlEndpoint {
        self.endpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub fn graphql_url(&self) -> String {
        self.control.graphql_url()
    }

    pub fn control(&self) -> &dyn NodeControl {
        self.control.as_ref()
    }

    pub fn is_running(&self) -> bool {
        self.control.is_running()
    }

    pub fn pid(&self) -> Option<u32> {
        self.control.pid()
    }

    pub fn p2p_peer_id(&self) -> Option<String> {
        self.control.p2p_peer_id()
    }

    pub fn p2p_listen_addresses(&self) -> Vec<String> {
        self.control.p2p_listen_addresses()
    }

    pub async fn wait_exited(&self) {
        self.control.wait_exited().await;
    }

    pub async fn wait_event_sources_ready(&self, timeout: Duration) -> Result<(), ClusterError> {
        self.control.wait_event_sources_ready(timeout).await
    }

    pub async fn kill(&self) -> Result<(), ClusterError> {
        self.control.kill().await
    }

    pub async fn restart(&self) -> Result<GraphqlEndpoint, ClusterError> {
        let url = self.control.restart().await?;
        let updated = GraphqlEndpoint::anonymous(url);
        *self
            .endpoint
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = updated.clone();
        Ok(updated)
    }

    pub async fn shutdown(&self) -> Result<(), ClusterError> {
        self.control.shutdown().await
    }
}

/// A cluster of `K >= 1` nodes owned by the host for a trial.
pub struct EvalCluster {
    nodes: Vec<NodeHandle>,
    scope: Scope,
}

impl EvalCluster {
    pub fn new(nodes: Vec<NodeHandle>, scope: Scope) -> Result<Self, ClusterError> {
        if nodes.is_empty() {
            return Err(ClusterError::InvalidClusterSize(0));
        }
        Ok(Self { nodes, scope })
    }

    pub fn scope(&self) -> Scope {
        self.scope
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn nodes(&self) -> &[NodeHandle] {
        &self.nodes
    }

    pub fn primary(&self) -> &NodeHandle {
        &self.nodes[0]
    }

    pub fn node(&self, index: usize) -> Result<&NodeHandle, ClusterError> {
        self.nodes
            .get(index)
            .ok_or(ClusterError::NodeIndexOutOfRange {
                index,
                count: self.nodes.len(),
            })
    }

    pub fn resolve_index(&self, target: Option<NodeTarget>) -> Result<usize, ClusterError> {
        match target.unwrap_or(NodeTarget::Primary) {
            NodeTarget::Primary => Ok(0),
            NodeTarget::Index(index) => {
                if index < self.nodes.len() {
                    Ok(index)
                } else {
                    Err(ClusterError::NodeIndexOutOfRange {
                        index,
                        count: self.nodes.len(),
                    })
                }
            }
            NodeTarget::All => Err(ClusterError::AllTargetUnsupportedForSubmission),
        }
    }

    pub fn resolve_indices(&self, target: Option<NodeTarget>) -> Result<Vec<usize>, ClusterError> {
        match target.unwrap_or(NodeTarget::Primary) {
            NodeTarget::Primary => Ok(vec![0]),
            NodeTarget::Index(index) => {
                if index < self.nodes.len() {
                    Ok(vec![index])
                } else {
                    Err(ClusterError::NodeIndexOutOfRange {
                        index,
                        count: self.nodes.len(),
                    })
                }
            }
            NodeTarget::All => Ok((0..self.nodes.len()).collect()),
        }
    }

    pub fn peer_node_dids(&self) -> Vec<String> {
        self.nodes
            .iter()
            .skip(1)
            .map(|node| node.did().to_owned())
            .collect()
    }

    pub async fn kill_node(&self, index: usize) -> Result<(), ClusterError> {
        self.node(index)?.kill().await
    }

    pub async fn restart_node(
        &self,
        index: usize,
        tenant: &mut TenantHandle,
    ) -> Result<(), ClusterError> {
        let node = self.node(index)?;
        node.restart().await?;
        tenant.refresh_access_for_node(index, &node.graphql_url())
    }

    pub async fn shutdown(&self) {
        for node in &self.nodes {
            if let Err(error) = node.shutdown().await {
                tracing::warn!(
                    node_did = %node.did(),
                    error = %error,
                    "eval cluster node did not shut down cleanly"
                );
            }
        }
    }
}

/// Authenticated tenant credentials and per-node client-signed [`ConfigAccess::Graphql`] handles.
pub struct TenantHandle {
    tenant_id: Option<String>,
    user_identity: Arc<dyn NodeIdentity>,
    signing_capability: ClientSigningCapability,
    access: Vec<ConfigAccess>,
    nodes: Vec<NodeAccess>,
    workspace_root: PathBuf,
}

/// How a client of a node authenticates to it.
#[derive(Clone)]
enum NodeAccess {
    /// With an identity token, to a node that decides access in its own
    /// store.
    IdentityToken,
    /// As a client of the runtime `node`, which decides access on Vera: the
    /// delegation audience is read from the runtime's own status, and the
    /// actor is the capability's own.
    Runtime { node: String },
}

impl NodeAccess {
    fn of(node: &NodeHandle) -> Self {
        match node.control().document_acp() {
            DocumentAcp::Local => Self::IdentityToken,
            DocumentAcp::Vera => Self::Runtime {
                node: node.did().to_owned(),
            },
        }
    }

    fn open(
        &self,
        url: &str,
        actor_did: &str,
        capability: &ClientSigningCapability,
    ) -> Result<ConfigAccess, ClusterError> {
        let authentication =
            |error: gents_store::config_client::ConfigClientError| ClusterError::Authentication {
                detail: error.to_string(),
            };
        let endpoint = match self {
            Self::IdentityToken => GraphqlEndpoint::as_principal(url, actor_did)
                .with_client_signing_capability(capability.clone())
                .map_err(authentication)?,
            Self::Runtime { node } => {
                if capability.did() != actor_did {
                    return Err(ClusterError::Authentication {
                        detail: format!(
                            "{actor_did} cannot act on {node} under the signing key of {}",
                            capability.did()
                        ),
                    });
                }
                gents_store::config_client::runtime_endpoints::RuntimeEndpoints::new(
                    capability.clone(),
                )
                .endpoint(node, url)
                .map_err(authentication)?
            }
        };
        gents_observe::lifecycle_hooks::compose_endpoint(
            endpoint.with_client_signed_agent_creates(),
        )
        .map(ConfigAccess::Graphql)
        .map_err(|error| ClusterError::Authentication {
            detail: error.to_string(),
        })
    }
}

impl TenantHandle {
    pub fn from_cluster(
        cluster: &EvalCluster,
        user_identity: Arc<dyn NodeIdentity>,
        signing_capability: ClientSigningCapability,
        workspace_root: PathBuf,
    ) -> Result<Self, ClusterError> {
        let nodes: Vec<NodeAccess> = cluster.nodes().iter().map(NodeAccess::of).collect();
        let access = cluster
            .nodes()
            .iter()
            .zip(&nodes)
            .map(|(node, access)| {
                access.open(
                    &node.graphql_url(),
                    user_identity.did(),
                    &signing_capability,
                )
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Self {
            tenant_id: None,
            user_identity,
            signing_capability,
            access,
            nodes,
            workspace_root,
        })
    }

    pub fn with_tenant_id(mut self, tenant_id: impl Into<String>) -> Self {
        self.tenant_id = Some(tenant_id.into());
        self
    }

    pub fn tenant_id(&self) -> Option<&str> {
        self.tenant_id.as_deref()
    }

    pub fn user_did(&self) -> &str {
        self.user_identity.did()
    }

    pub fn user_identity(&self) -> &dyn NodeIdentity {
        self.user_identity.as_ref()
    }

    pub fn user_identity_arc(&self) -> Arc<dyn NodeIdentity> {
        self.user_identity.clone()
    }

    pub fn signing_capability(&self) -> &ClientSigningCapability {
        &self.signing_capability
    }

    pub fn workspace_root(&self) -> &Path {
        &self.workspace_root
    }

    pub fn primary_access(&self) -> &ConfigAccess {
        &self.access[0]
    }

    pub fn access(&self, index: usize) -> Result<&ConfigAccess, ClusterError> {
        self.access
            .get(index)
            .ok_or(ClusterError::NodeIndexOutOfRange {
                index,
                count: self.access.len(),
            })
    }

    pub fn refresh_access_for_node(
        &mut self,
        index: usize,
        graphql_url: &str,
    ) -> Result<(), ClusterError> {
        let count = self.access.len();
        let (Some(slot), Some(node)) = (self.access.get_mut(index), self.nodes.get(index)) else {
            return Err(ClusterError::NodeIndexOutOfRange { index, count });
        };
        *slot = node.open(
            graphql_url,
            self.user_identity.did(),
            &self.signing_capability,
        )?;
        Ok(())
    }
}

/// Builds a client-signed authenticated [`ConfigAccess::Graphql`] for `actor_did` against `url`.
pub fn authenticated_graphql_access(
    url: &str,
    actor_did: &str,
    capability: &ClientSigningCapability,
) -> Result<ConfigAccess, ClusterError> {
    NodeAccess::IdentityToken.open(url, actor_did, capability)
}

/// Persisted incremental record of stage-to-request bindings written by the host
/// as stages run, so mid-stage crashes leave durable host-owned history.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageBindingRecord {
    pub trial_id: String,
    pub node_did: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub peer_node_dids: Vec<String>,
    pub session_id: String,
    pub stages: BTreeMap<String, StageBindingEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StageBindingEntry {
    pub node_index: usize,
    pub node_did: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed_doc_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub terminal_state: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure_kind: Option<String>,
}

/// Thread-safe incremental writer for [`StageBindingRecord`].
pub struct StageBindingStore {
    path: Option<PathBuf>,
    state: Mutex<StageBindingRecord>,
}

impl StageBindingStore {
    pub fn new(
        trial_dir: &Path,
        trial_id: &str,
        node_did: &str,
        peer_node_dids: Vec<String>,
        session_id: &str,
    ) -> Self {
        let path = (!trial_dir.as_os_str().is_empty()).then(|| trial_dir.join(STAGE_BINDINGS_FILE));
        let store = Self {
            path,
            state: Mutex::new(StageBindingRecord {
                trial_id: trial_id.to_owned(),
                node_did: node_did.to_owned(),
                peer_node_dids,
                session_id: session_id.to_owned(),
                stages: BTreeMap::new(),
            }),
        };
        store.flush();
        store
    }

    pub async fn record_submitted_async(
        &self,
        stage_id: &str,
        node_index: usize,
        node_did: &str,
        request_id: Option<&str>,
        seed_doc_id: Option<&str>,
    ) {
        self.apply_submitted(stage_id, node_index, node_did, request_id, seed_doc_id);
        self.flush_async().await;
    }

    pub fn record_submitted(
        &self,
        stage_id: &str,
        node_index: usize,
        node_did: &str,
        request_id: Option<&str>,
        seed_doc_id: Option<&str>,
    ) {
        self.apply_submitted(stage_id, node_index, node_did, request_id, seed_doc_id);
        self.flush_sync();
    }

    fn apply_submitted(
        &self,
        stage_id: &str,
        node_index: usize,
        node_did: &str,
        request_id: Option<&str>,
        seed_doc_id: Option<&str>,
    ) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.stages.entry(stage_id.to_owned()).or_default();
        entry.node_index = node_index;
        entry.node_did = node_did.to_owned();
        if let Some(id) = request_id {
            entry.request_id = Some(id.to_owned());
        }
        if let Some(doc_id) = seed_doc_id {
            entry.seed_doc_id = Some(doc_id.to_owned());
        }
    }

    pub async fn record_finished_async(
        &self,
        stage_id: &str,
        terminal_state: Option<&str>,
        failure_kind: Option<&str>,
    ) {
        self.apply_finished(stage_id, terminal_state, failure_kind);
        self.flush_async().await;
    }

    pub fn record_finished(
        &self,
        stage_id: &str,
        terminal_state: Option<&str>,
        failure_kind: Option<&str>,
    ) {
        self.apply_finished(stage_id, terminal_state, failure_kind);
        self.flush_sync();
    }

    fn apply_finished(
        &self,
        stage_id: &str,
        terminal_state: Option<&str>,
        failure_kind: Option<&str>,
    ) {
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = guard.stages.entry(stage_id.to_owned()).or_default();
        entry.terminal_state = terminal_state.map(str::to_owned);
        entry.failure_kind = failure_kind.map(str::to_owned);
    }

    pub fn snapshot(&self) -> StageBindingRecord {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn flush_async(&self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let snapshot = self.snapshot();
        nuclei::task::spawn_blocking(move || flush_binding_record(&path, &snapshot)).await;
    }

    fn flush_sync(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let snapshot = self.snapshot();
        flush_binding_record(path, &snapshot);
    }

    fn flush(&self) {
        self.flush_sync();
    }
}

fn flush_binding_record(path: &Path, snapshot: &StageBindingRecord) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Err(error) = write_json_atomically(path, snapshot) {
        tracing::warn!(
            path = %path.display(),
            error = %format!("{error:#}"),
            "eval stage bindings were not persisted"
        );
    }
}

pub fn read_stage_bindings(trial_dir: &Path) -> Option<StageBindingRecord> {
    let bytes = std::fs::read(trial_dir.join(STAGE_BINDINGS_FILE)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placement_validates_scope_and_cluster_size() {
        assert!(Placement::dedicated_single().validate().is_ok());
        assert_eq!(Placement::dedicated_single().node_count(), 1);
        assert!(Placement::dedicated_cluster(2).validate().is_ok());
        assert_eq!(Placement::dedicated_cluster(3).node_count(), 3);
        assert!(matches!(
            Placement::dedicated_cluster(1).validate(),
            Err(ClusterError::InvalidClusterSize(1))
        ));
        assert!(Placement::pooled_single().validate().is_ok());
        assert_eq!(Placement::pooled_single().node_count(), 1);
        assert!(matches!(
            Placement {
                nodes: NodeTopology::Cluster(2),
                scope: Scope::Pooled,
            }
            .validate(),
            Err(ClusterError::MultiNodePooledNotYetSupported)
        ));
    }

    #[test]
    fn in_process_ceiling_budgets_by_node_count() {
        assert_eq!(
            trial_ceiling_for_nodes(8, Isolation::Embedded, 1),
            EMBEDDED_TRIAL_CEILING
        );
        assert_eq!(
            trial_ceiling_for_nodes(8, Isolation::Embedded, 2),
            EMBEDDED_TRIAL_CEILING / 2
        );
        assert_eq!(trial_ceiling_for_nodes(8, Isolation::Embedded, 4), 1);
        assert_eq!(trial_ceiling_for_nodes(8, Isolation::Process, 3), 8);
    }

    #[test]
    fn stage_binding_store_persists_incrementally() {
        let dir = tempfile::tempdir().unwrap();
        let store = StageBindingStore::new(
            dir.path(),
            "trial-1",
            "did:key:primary",
            vec!["did:key:peer1".into()],
            "sess-1",
        );
        store.record_submitted("s1", 0, "did:key:primary", Some("req-1"), None);
        let after_submit = read_stage_bindings(dir.path()).expect("persisted after submit");
        assert_eq!(
            after_submit.stages["s1"].request_id.as_deref(),
            Some("req-1")
        );
        assert_eq!(after_submit.stages["s1"].terminal_state, None);

        store.record_finished("s1", Some("completed"), None);
        let after_finish = read_stage_bindings(dir.path()).expect("persisted after finish");
        assert_eq!(
            after_finish.stages["s1"].terminal_state.as_deref(),
            Some("completed")
        );
        assert_eq!(after_finish.peer_node_dids, vec!["did:key:peer1"]);
    }
}
