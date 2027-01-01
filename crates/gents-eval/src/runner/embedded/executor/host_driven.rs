use futures::future::BoxFuture;
use rapidhash::{HashMapExt, RapidHashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use gents::DocumentRuntimeOptions;
use gents_store::config_client::{ClientSigningCapability, GraphqlEndpoint};
use gents_store::identity::NodeIdentity;
use nuclei::sync::{watch, CancellationToken, Semaphore};

use super::evidence::anchor;
use super::install::{install, install_with_runtime_workspace, InstalledTrial};
use super::pooled_provisioner::MultiTenantProvisioner;
use super::scope::{TrialScope, TrialScopeHandle};
use super::shared_ledger::SharedLedger;
use super::stage::{run_stages, StageEnv};
use super::usage::{subject_usage, trial_charge, trial_rows, TrialRows};
use super::{
    close, harnessed, infrastructure, observed_live, opened, recollect_retained,
    trial_denied_read_paths, trial_tool_ceiling, unprovisioned, SETTLE_QUIET,
};
use crate::runner::cluster::in_process::EventSourcesReadyObserver;
use crate::runner::cluster::topology::{admit_trial_nodes, multi_node_case, TrialExecutorKind};
use crate::runner::cluster::{
    prepare_home_for_server, prepare_home_for_server_with_mount_paths, AfterWaveIsolationOracle,
    ChildBashMode, ChildProcessConfig, ChildProcessNodeControl, ClusterError, ContainerSpec,
    EvalCluster, InProcessNodeControl, InProcessNodeSpec, LeasedTenant, NodeControl as _,
    NodeHandle, Placement, PooledServerGeneration, PooledTenantProvisioner, PooledWaveSpec, Scope,
    StageBindingStore, TenantHandle, WaveIsolationOracle, WaveOracleReport,
};
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome};
use crate::runner::executor::{
    Capture, Isolation, TrialEvidence, TrialExecutor, TrialLocator, TrialSpec,
};
use crate::runner::harness::server::FixtureServer;
use crate::runner::EMBEDDED_TRIAL_CEILING;

const INSTALL_CONCURRENCY: usize = 2;

pub type ClusterReadyHook = Arc<dyn Fn(&str, &EvalCluster) + Send + Sync>;

#[derive(Clone)]
pub enum NodeBackend {
    ChildProcess {
        binary: PathBuf,
    },
    InProcess {
        runtime_options: Box<DocumentRuntimeOptions>,
    },
}

enum ProvisionedNodes {
    ChildProcess {
        home_dirs: Vec<PathBuf>,
        node_dids: Vec<String>,
        installed: Vec<InstalledTrial>,
        fixture: Option<FixtureServer>,
        bound_spec: TrialSpec,
    },
    InProcess {
        homes: Vec<EmbeddedHome>,
        installed: Vec<InstalledTrial>,
        fixture: Option<FixtureServer>,
        bound_spec: TrialSpec,
    },
}

struct ProvisionedHomes {
    node_dids: Vec<String>,
    home_dirs: Vec<PathBuf>,
    retained_homes: Vec<EmbeddedHome>,
    installed_per_node: Vec<InstalledTrial>,
}

struct ProvisionedCluster {
    nodes: ProvisionedNodes,
    locator: TrialLocator,
    workspace: PathBuf,
    ledger: SharedLedger,
}

impl ProvisionedCluster {
    /// Closes a cluster that runs no trial: its open homes, then the ledger
    /// they verify against.
    async fn close(self) {
        close_provisioned(self.nodes).await;
        self.ledger.shutdown().await;
    }
}

/// Bounded I/O budgets used during cancelled/timed-out trial teardown so
/// graceful cleanup finishes inside `TRIAL_TIMEOUT_TEARDOWN_GRACE`.
const CANCEL_INTERRUPT_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const CANCEL_TEARDOWN_IO_BUDGET: std::time::Duration = std::time::Duration::from_secs(10);
const CANCEL_SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_secs(15);

struct LeasedGuard {
    wave: Arc<PooledServerGeneration>,
    leased: Option<LeasedTenant>,
    scope: TrialScopeHandle,
    cleanup: gents_store::drop_cleanup::DropCleanup,
    interrupted: bool,
}

impl LeasedGuard {
    fn tenant(&self) -> &LeasedTenant {
        self.leased
            .as_ref()
            .expect("LeasedGuard holds leased tenant until finish or drop")
    }

    fn spawn_fallback_interrupt(
        &self,
        access: gents_store::config_client::ConfigAccess,
        snapshot: TrialScope,
        trial_id: String,
    ) {
        if !self.interrupted && self.wave.cluster().primary().is_running() {
            self.cleanup.spawn(async move {
                if nuclei::time::timeout(
                    CANCEL_INTERRUPT_BUDGET,
                    interrupt_trial_requests(&access, &snapshot, &trial_id),
                )
                .await
                .is_err()
                {
                    tracing::warn!(
                        trial_id = %trial_id,
                        "timed out interrupting pooled trial requests on fallback cleanup"
                    );
                }
            });
        }
    }

    fn take(mut self, cancelled: bool) -> LeasedTenant {
        let leased = self
            .leased
            .take()
            .expect("LeasedGuard holds leased tenant until finish or drop");
        if cancelled {
            self.spawn_fallback_interrupt(
                leased.tenant.primary_access().clone(),
                self.scope.snapshot(),
                leased.trial_id.clone(),
            );
        }
        leased
    }
}

impl Drop for LeasedGuard {
    fn drop(&mut self) {
        if let Some(mut leased) = self.leased.take() {
            let snapshot = self.scope.snapshot();
            leased
                .installed_agent_dids
                .extend(snapshot.agent_dids.iter().cloned());
            leased
                .installed_trigger_ids
                .extend(snapshot.trigger_ids.iter().cloned());
            leased
                .installed_session_ids
                .extend(snapshot.session_ids.iter().cloned());
            leased
                .installed_request_ids
                .extend(snapshot.stage_request_ids.iter().cloned());
            self.spawn_fallback_interrupt(
                leased.tenant.primary_access().clone(),
                snapshot,
                leased.trial_id.clone(),
            );
            self.wave.register_leased_sync(leased);
        }
    }
}

async fn interrupt_trial_requests(
    access: &gents_store::config_client::ConfigAccess,
    scope: &TrialScope,
    trial_id: &str,
) -> bool {
    let set = match super::scope::resolve_trial_requests(access, scope).await {
        Ok(set) => set,
        Err(error) => {
            tracing::warn!(
                trial_id = %trial_id,
                error = %format!("{error:#}"),
                "could not resolve pooled trial requests for interruption"
            );
            return false;
        }
    };
    let mut all_ok = true;
    for row in &set.requests {
        let terminal = row
            .lifecycle_state
            .as_deref()
            .and_then(|state| {
                gents_protocol::request_lifecycle::RequestLifecycleState::parse(state).ok()
            })
            .is_some_and(|state| state.is_terminal());
        if terminal || row.doc_id.is_empty() {
            continue;
        }
        let Some(node_did) = row.node_did.as_deref().filter(|did| !did.is_empty()) else {
            continue;
        };
        if let Err(error) =
            gents_session::request::interrupt::interrupt_request_by_doc_id_with_access(
                access,
                &row.doc_id,
                node_did,
                row.requester_did.as_deref(),
            )
            .await
        {
            tracing::warn!(
                trial_id = %trial_id,
                doc_id = %row.doc_id,
                error = %format!("{error:#}"),
                "could not interrupt pooled trial request"
            );
            all_ok = false;
        }
    }
    all_ok
}

struct ProvisionedPooled {
    wave: Arc<PooledServerGeneration>,
    leased: LeasedTenant,
    locator: TrialLocator,
}

/// Unified host-driven [`TrialExecutor`] supporting [`NodeBackend::ChildProcess`]
/// (default) and [`NodeBackend::InProcess`] (fast conformance, `K <= 4`), over
/// authenticated client-signed `ConfigAccess::Graphql` for both `Dedicated`
/// (`K=1` and `K>=2`) and `Pooled` (`K=1` wave-scoped shared servers).
pub struct HostDrivenExecutor {
    placement: Placement,
    backend: NodeBackend,
    runs_dir: PathBuf,
    edge: edge::Edge,
    install_gate: Arc<Semaphore>,
    provisioned: Mutex<RapidHashMap<String, ProvisionedCluster>>,
    provisioned_pooled: Mutex<RapidHashMap<String, ProvisionedPooled>>,
    active_waves: Mutex<RapidHashMap<String, Arc<PooledServerGeneration>>>,
    trial_waves: Mutex<RapidHashMap<String, String>>,
    pooled_runner: Option<(
        Arc<dyn PooledTenantProvisioner>,
        Arc<dyn WaveIsolationOracle>,
    )>,
    trial_workspace: Option<PathBuf>,
    claimed_workspace_override: Mutex<Option<String>>,
    evaluator: Option<(Arc<dyn NodeIdentity>, ClientSigningCapability)>,
    core_pack_archives: gents::core_packs::Archives<'static>,
    isolation: Isolation,
    container_spec: Option<ContainerSpec>,
    on_cluster_ready: Option<ClusterReadyHook>,
}

impl HostDrivenExecutor {
    pub fn child_process(
        binary: PathBuf,
        placement: Placement,
        runs_dir: PathBuf,
        edge: edge::Edge,
    ) -> Result<Self, ClusterError> {
        placement.validate()?;
        Ok(Self {
            placement,
            backend: NodeBackend::ChildProcess { binary },
            runs_dir,
            edge,
            install_gate: Arc::new(Semaphore::new(INSTALL_CONCURRENCY)),
            provisioned: Mutex::new(RapidHashMap::new()),
            provisioned_pooled: Mutex::new(RapidHashMap::new()),
            active_waves: Mutex::new(RapidHashMap::new()),
            trial_waves: Mutex::new(RapidHashMap::new()),
            pooled_runner: Some((
                Arc::new(MultiTenantProvisioner::new()),
                Arc::new(AfterWaveIsolationOracle),
            )),
            trial_workspace: None,
            claimed_workspace_override: Mutex::new(None),
            evaluator: None,
            core_pack_archives: gents_core_packs::archives(),
            isolation: Isolation::Process,
            container_spec: None,
            on_cluster_ready: None,
        })
    }

    pub fn in_process(
        runtime_options: DocumentRuntimeOptions,
        placement: Placement,
        runs_dir: PathBuf,
        edge: edge::Edge,
    ) -> Result<Self, ClusterError> {
        placement.validate()?;
        if placement.node_count() > EMBEDDED_TRIAL_CEILING {
            return Err(ClusterError::InProcessNodeLimitExceeded {
                requested: placement.node_count(),
                ceiling: EMBEDDED_TRIAL_CEILING,
            });
        }
        Ok(Self {
            placement,
            backend: NodeBackend::InProcess {
                runtime_options: Box::new(runtime_options),
            },
            runs_dir,
            edge,
            install_gate: Arc::new(Semaphore::new(INSTALL_CONCURRENCY)),
            provisioned: Mutex::new(RapidHashMap::new()),
            provisioned_pooled: Mutex::new(RapidHashMap::new()),
            active_waves: Mutex::new(RapidHashMap::new()),
            trial_waves: Mutex::new(RapidHashMap::new()),
            pooled_runner: Some((
                Arc::new(MultiTenantProvisioner::new()),
                Arc::new(AfterWaveIsolationOracle),
            )),
            trial_workspace: None,
            claimed_workspace_override: Mutex::new(None),
            evaluator: None,
            core_pack_archives: gents_core_packs::archives(),
            isolation: Isolation::Embedded,
            container_spec: None,
            on_cluster_ready: None,
        })
    }

    pub fn with_pooled_runner(
        mut self,
        provisioner: Arc<dyn PooledTenantProvisioner>,
        oracle: Arc<dyn WaveIsolationOracle>,
    ) -> Self {
        self.pooled_runner = Some((provisioner, oracle));
        self
    }

    pub fn placement(&self) -> Placement {
        self.placement
    }

    pub fn with_core_pack_archives(
        mut self,
        archives: gents::core_packs::Archives<'static>,
    ) -> Self {
        self.core_pack_archives = archives;
        self
    }

    pub fn contained(mut self) -> Self {
        self.isolation = Isolation::Contained;
        self
    }

    pub fn with_container_spec(mut self, spec: ContainerSpec) -> Self {
        self.isolation = Isolation::Contained;
        self.container_spec = Some(spec);
        self
    }

    pub fn with_trial_workspace(mut self, path: PathBuf) -> Self {
        if !path.as_os_str().is_empty() {
            self.trial_workspace = Some(path);
        }
        self
    }

    pub fn with_evaluator_identity(
        mut self,
        identity: Arc<dyn NodeIdentity>,
        capability: ClientSigningCapability,
    ) -> Self {
        self.evaluator = Some((identity, capability));
        self
    }

    pub fn with_on_cluster_ready(mut self, hook: ClusterReadyHook) -> Self {
        self.on_cluster_ready = Some(hook);
        self
    }

    fn provisioned(&self) -> std::sync::MutexGuard<'_, RapidHashMap<String, ProvisionedCluster>> {
        self.provisioned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn provisioned_pooled(
        &self,
    ) -> std::sync::MutexGuard<'_, RapidHashMap<String, ProvisionedPooled>> {
        self.provisioned_pooled
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn active_wave_for_trial(&self, trial_id: &str) -> Option<Arc<PooledServerGeneration>> {
        let wave_id = self
            .trial_waves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(trial_id)
            .cloned()?;
        self.active_waves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(&wave_id)
            .cloned()
    }

    async fn provision_pooled(
        &self,
        spec: &TrialSpec,
        wave: Arc<PooledServerGeneration>,
    ) -> Result<TrialLocator> {
        let (provisioner, _) = self
            .pooled_runner
            .as_ref()
            .ok_or(ClusterError::PooledProvisionerUnavailable)?;
        if multi_node_case(spec.node_count) {
            return Err(ClusterError::MultiNodePooledNotYetSupported.into());
        }
        let workload = wave.workload_for(&spec.trial_id);
        let leased = provisioner
            .lease_tenant(&wave.shared_server(), spec, workload)
            .await?;
        let locator = TrialLocator {
            trial_node_did: wave.cluster().primary().did().to_owned(),
            peer_node_dids: Vec::new(),
            session_id: uuid::Uuid::new_v4().to_string(),
            home_hint: spec
                .trial_dir
                .strip_prefix(&self.runs_dir)
                .ok()
                .and_then(Path::to_str)
                .map(ToOwned::to_owned),
        };
        let replaced = self.provisioned_pooled().insert(
            spec.trial_id.clone(),
            ProvisionedPooled {
                wave,
                leased,
                locator: locator.clone(),
            },
        );
        if replaced.is_some() {
            tracing::warn!(
                trial_id = %spec.trial_id,
                "pooled eval trial was provisioned twice; replacing older tenant lease"
            );
        }
        Ok(locator)
    }

    async fn run_pooled(
        &self,
        spec: &TrialSpec,
        cancel: CancellationToken,
        provisioned: ProvisionedPooled,
    ) -> TrialEvidence {
        let ProvisionedPooled {
            wave,
            leased,
            locator,
        } = provisioned;
        let cluster = wave.cluster();
        if let Some(hook) = &self.on_cluster_ready {
            hook(&spec.trial_id, cluster);
        }
        let installed = InstalledTrial {
            agent_did: leased.agent_did.clone(),
            agent_dids: leased.installed_agent_dids.clone(),
            trigger_ids: leased.installed_trigger_ids.clone(),
            session_ids: leased.installed_session_ids.clone(),
            request_ids: leased.installed_request_ids.clone(),
        };
        let scope = TrialScopeHandle::new(TrialScope::from_installed(
            &locator.trial_node_did,
            &locator.session_id,
            &installed,
        ));
        let mut leased_guard = LeasedGuard {
            wave: wave.clone(),
            leased: Some(leased),
            scope: scope.clone(),
            cleanup: gents_store::drop_cleanup::DropCleanup::on(self.edge.clone()),
            interrupted: false,
        };
        let bindings = StageBindingStore::new(
            &spec.trial_dir,
            &spec.trial_id,
            &locator.trial_node_did,
            Vec::new(),
            &locator.session_id,
        );
        // Bind `$evaluator` consistently to the trial's TenantUser DID across
        // fixtures, stage seeds, `signed_by: "$evaluator"`, and captures.
        let mut effective_spec = spec.clone();
        if let Some(tenant_user_did) = leased_guard.tenant().tenant.primary_access().actor_did() {
            effective_spec.evaluator_did = tenant_user_did;
        }
        let env = StageEnv {
            agent_did: &leased_guard.tenant().agent_did,
            peer_agent_dids: &[],
            cancel: &cancel,
            cluster,
            tenant: &leased_guard.tenant().tenant,
            pooled_wave_concurrency: Some(wave.effective_concurrency()),
            locator: &locator,
            scopes: std::slice::from_ref(&scope),
            fixture: None,
            bindings: Some(&bindings),
            settle_quiet: SETTLE_QUIET,
        };
        let provenance = wave.provenance_for(&spec.trial_id);
        let mut initial_snapshot = TrialEvidence::infrastructure(locator.clone());
        initial_snapshot.trial_scope = Some(scope.snapshot().to_record());
        initial_snapshot.pooled = Some(provenance.clone());
        spec.partial_evidence.store(initial_snapshot);

        let stages = observed_live(
            &effective_spec,
            leased_guard.tenant().tenant.primary_access(),
            &locator,
            &scope,
            run_stages(&effective_spec, &env),
        )
        .await;

        let stage_requests: Vec<&str> = stages
            .iter()
            .filter_map(|stage| stage.request_id.as_deref())
            .collect();
        let stage_request_ids: Vec<String> =
            stage_requests.iter().map(|id| (*id).to_owned()).collect();
        for request_id in &stage_requests {
            scope.record_stage_request(request_id);
        }
        let final_scope = scope.snapshot();
        let final_scope_record = final_scope.to_record();
        let mut partial_snapshot = TrialEvidence::new(
            locator.clone(),
            stages.clone(),
            crate::TrialUsage::default(),
            anchor(&stages),
        );
        partial_snapshot.trial_scope = Some(final_scope_record.clone());
        partial_snapshot.pooled = Some(provenance.clone());
        spec.partial_evidence.store(partial_snapshot);

        if cancel.is_cancelled() && cluster.primary().is_running() {
            leased_guard.interrupted = matches!(
                nuclei::time::timeout(
                    CANCEL_INTERRUPT_BUDGET,
                    interrupt_trial_requests(
                        leased_guard.tenant().tenant.primary_access(),
                        &final_scope,
                        &spec.trial_id,
                    ),
                )
                .await,
                Ok(true)
            );
        }
        let rows = if cluster.primary().is_running() {
            let fut = trial_rows(leased_guard.tenant().tenant.primary_access(), &final_scope);
            if cancel.is_cancelled() {
                nuclei::time::timeout(CANCEL_TEARDOWN_IO_BUDGET, fut)
                    .await
                    .ok()
            } else {
                Some(fut.await)
            }
        } else {
            None
        };

        // Persist per-trial request lineage and provider transcript sidecars
        // before wave teardown wipes the shared server store, so `eval trial --requests`,
        // `eval export`, and recollection remain available after pooled waves finish.
        if cluster.primary().is_running() {
            let precomputed_usage = rows.as_ref().and_then(|res| {
                res.as_ref().ok().map(|trial_rows| {
                    crate::runner::embedded::transcript::token_usage_for_rows(
                        &trial_rows.requests,
                        &trial_rows.calls,
                    )
                })
            });
            let fut = persist_trial_sidecars(
                &spec.trial_dir,
                leased_guard.tenant().tenant.primary_access(),
                &locator.trial_node_did,
                &locator.session_id,
                &stage_request_ids,
                &final_scope_record,
                precomputed_usage,
            );
            if cancel.is_cancelled() {
                let _ = nuclei::time::timeout(CANCEL_TEARDOWN_IO_BUDGET, fut).await;
            } else {
                fut.await;
            }
        }

        // Merge runtime-discovered sessions, requests, agents, and triggers so
        // the after-wave cross-tenant isolation oracle probes everything created
        // during the trial, not only pre-installed fixtures.
        let mut leased = leased_guard.take(cancel.is_cancelled());
        leased
            .installed_agent_dids
            .extend(final_scope.agent_dids.iter().cloned());
        leased
            .installed_trigger_ids
            .extend(final_scope.trigger_ids.iter().cloned());
        leased
            .installed_session_ids
            .extend(final_scope.session_ids.iter().cloned());
        leased
            .installed_request_ids
            .extend(final_scope.stage_request_ids.iter().cloned());
        if let Some(Ok(ref trial_rows)) = rows {
            for req in &trial_rows.requests {
                if let Some(ref rid) = req.request_id {
                    leased.installed_request_ids.insert(rid.clone());
                }
                if let Some(ref sid) = req.session_id {
                    leased.installed_session_ids.insert(sid.clone());
                }
                if let Some(ref did) = req.agent_did {
                    leased.installed_agent_dids.insert(did.clone());
                }
            }
        }
        wave.register_leased(leased).await;

        let (usage, subject_usage) = match rows {
            Some(Ok(rows)) => (
                trial_charge(&rows).usage,
                subject_usage(&rows, &locator.session_id, &stage_requests),
            ),
            Some(Err(error)) => {
                tracing::warn!(
                    trial_id = %spec.trial_id,
                    error = %format!("{error:#}"),
                    "pooled trial usage could not be read after stage execution; preserving stage evidence"
                );
                (crate::TrialUsage::default(), None)
            }
            None => (crate::TrialUsage::default(), None),
        };
        let anchor = anchor(&stages);
        let mut evidence = TrialEvidence::new(locator, stages, usage, anchor);
        evidence.subject_usage = subject_usage;
        evidence.trial_scope = Some(final_scope_record);
        evidence.pooled = Some(provenance);
        persist_trial_evidence_sidecar(&spec.trial_dir, &evidence).await;
        evidence
    }

    fn workspace_dir_for_trial(&self, trial_id: &str, trial_dir: &Path) -> PathBuf {
        if let Some(override_dir) = &self.trial_workspace {
            let mut claimed = self
                .claimed_workspace_override
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            match claimed.as_deref() {
                None => {
                    *claimed = Some(trial_id.to_owned());
                    return override_dir.clone();
                }
                Some(owner) if owner == trial_id => return override_dir.clone(),
                Some(owner) => {
                    tracing::warn!(
                        trial_id,
                        claimed_by = owner,
                        "trial workspace override already claimed; isolating this trial under its trial directory"
                    );
                }
            }
        }
        trial_dir.join("workspace")
    }

    fn node_home_dir(trial_dir: &Path, index: usize) -> PathBuf {
        if index == 0 {
            trial_dir.join("home")
        } else {
            trial_dir.join("peers").join(format!("node-{index}"))
        }
    }

    fn bash_mode_for(&self, host_bash: bool) -> ChildBashMode {
        if !host_bash {
            ChildBashMode::Off
        } else if self.isolation == Isolation::Contained {
            ChildBashMode::Unrestricted
        } else {
            ChildBashMode::WorkspaceWrite
        }
    }

    fn executor_kind(&self) -> TrialExecutorKind {
        match self.backend {
            NodeBackend::ChildProcess { .. } => TrialExecutorKind::ChildProcess,
            NodeBackend::InProcess { .. } => TrialExecutorKind::InProcess,
        }
    }

    /// Whether the trial runs a dedicated cluster of its own
    /// (`Eval.multiNodeAdmission`).
    fn clustered(&self, spec: &TrialSpec) -> Result<bool, ClusterError> {
        admit_trial_nodes(
            spec.node_count,
            self.executor_kind(),
            self.container_spec.is_some(),
        )
    }

    /// A case of two or more nodes runs a dedicated cluster of its own,
    /// whatever the executor places a single-node trial on.
    fn placement_for(&self, spec: &TrialSpec) -> Result<Placement, ClusterError> {
        Ok(if self.clustered(spec)? {
            Placement::dedicated_cluster(spec.node_count)
        } else {
            self.placement
        })
    }

    async fn provision_cluster(&self, spec: &TrialSpec) -> Result<TrialLocator> {
        anyhow::ensure!(
            self.evaluator.is_some(),
            "host-driven eval requires a held evaluator signing identity"
        );
        let workspace = self.workspace_dir_for_trial(&spec.trial_id, &spec.trial_dir);
        std::fs::create_dir_all(&workspace)
            .with_context(|| format!("creating {}", workspace.display()))?;
        anyhow::ensure!(
            !(self.container_spec.is_some()
                && crate::runner::harness::trial_server(spec)?.is_some()),
            "contained --network none trials cannot reach host loopback fixture servers"
        );
        let placement = self.placement_for(spec)?;
        placement.validate()?;
        let node_count = placement.node_count();
        let (bound_spec, fixture) = harnessed(spec).await?;
        let _permit = self
            .install_gate
            .acquire()
            .await
            .context("install gate closed")?;

        let runtime_workspace = if self.container_spec.is_some() {
            PathBuf::from("/workspace")
        } else {
            workspace.clone()
        };
        let ledger = SharedLedger::start(&self.edge, self.clustered(spec)?).await?;
        let homes = self
            .provision_homes(
                spec,
                &bound_spec,
                node_count,
                &workspace,
                &runtime_workspace,
                &ledger,
            )
            .await;
        let ProvisionedHomes {
            node_dids,
            home_dirs,
            retained_homes,
            installed_per_node,
        } = match homes {
            Ok(homes) => homes,
            Err(error) => {
                ledger.shutdown().await;
                return Err(error);
            }
        };

        let locator = TrialLocator {
            trial_node_did: node_dids[0].clone(),
            peer_node_dids: node_dids[1..].to_vec(),
            session_id: uuid::Uuid::new_v4().to_string(),
            home_hint: spec
                .trial_dir
                .strip_prefix(&self.runs_dir)
                .ok()
                .and_then(Path::to_str)
                .map(ToOwned::to_owned),
        };

        let nodes = match &self.backend {
            NodeBackend::ChildProcess { .. } => ProvisionedNodes::ChildProcess {
                home_dirs,
                node_dids,
                installed: installed_per_node,
                fixture,
                bound_spec,
            },
            NodeBackend::InProcess { .. } => ProvisionedNodes::InProcess {
                homes: retained_homes,
                installed: installed_per_node,
                fixture,
                bound_spec,
            },
        };

        let replaced = self.provisioned().insert(
            spec.trial_id.clone(),
            ProvisionedCluster {
                nodes,
                locator: locator.clone(),
                workspace,
                ledger,
            },
        );
        if let Some(replaced) = replaced {
            tracing::warn!(
                trial_id = %spec.trial_id,
                "eval trial cluster was provisioned twice; replacing the older one"
            );
            replaced.close().await;
        }
        Ok(locator)
    }

    /// Creates and installs the home of each node in turn, the first before
    /// the rest: the homes of a shared ledger are created one after another
    /// under the first's owner key (`DocumentAcpChoice.builtInDefiner`).
    async fn provision_homes(
        &self,
        spec: &TrialSpec,
        bound_spec: &TrialSpec,
        node_count: usize,
        workspace: &Path,
        runtime_workspace: &Path,
        ledger: &SharedLedger,
    ) -> Result<ProvisionedHomes> {
        let (evaluator, capability) = self
            .evaluator
            .as_ref()
            .context("host-driven eval requires a held evaluator signing identity")?;
        let mut node_dids = Vec::with_capacity(node_count);
        let mut home_dirs: Vec<PathBuf> = Vec::with_capacity(node_count);
        let mut retained_homes = Vec::new();
        let mut installed_per_node = Vec::with_capacity(node_count);

        for index in 0..node_count {
            let dir = Self::node_home_dir(&spec.trial_dir, index);
            let acp = ledger.home_acp(home_dirs.first().map(PathBuf::as_path));
            let mut home = match opened(&self.edge, {
                let dir = dir.clone();
                move || async move { EmbeddedHome::create_retained_with_acp(&dir, None, acp).await }
            })
            .await
            {
                Ok(home) => home,
                Err(error) => {
                    for prev in retained_homes {
                        close(prev).await;
                    }
                    return Err(error);
                }
            };
            home.set_evaluator(evaluator.clone(), capability.clone());
            let node_spec = TrialSpec {
                fixtures: bound_spec.fixtures.for_node(index),
                ..bound_spec.clone()
            };
            let installed = match install_with_runtime_workspace(
                &node_spec,
                &home,
                workspace,
                runtime_workspace,
                self.core_pack_archives,
                self.isolation,
            )
            .await
            {
                Ok(installed) => installed,
                Err(error) => {
                    close(home).await;
                    for prev in retained_homes {
                        close(prev).await;
                    }
                    return Err(error);
                }
            };
            let did = home.did().to_owned();
            installed_per_node.push(installed);
            node_dids.push(did.clone());
            home_dirs.push(dir.clone());
            match &self.backend {
                NodeBackend::ChildProcess { .. } => {
                    close(home).await;
                    gents_store::local::home::wait_for_store_release(&dir, &dir.join("data"))
                        .await
                        .context("waiting for trial home store lock release before spawning child server")?;
                    let prep_dir = dir.clone();
                    let prep_did = did.clone();
                    let prep_workspace = workspace.to_path_buf();
                    let containerized = self.container_spec.is_some();
                    nuclei::task::spawn_blocking(move || {
                        if containerized {
                            prepare_home_for_server_with_mount_paths(
                                &prep_dir,
                                &prep_did,
                                Path::new("/eval/home"),
                                Path::new("/workspace"),
                            )
                        } else {
                            prepare_home_for_server(&prep_dir, &prep_did, &prep_workspace)
                        }
                    })
                    .await?;
                }
                NodeBackend::InProcess { .. } => {
                    retained_homes.push(home);
                }
            }
        }

        Ok(ProvisionedHomes {
            node_dids,
            home_dirs,
            retained_homes,
            installed_per_node,
        })
    }

    /// Runs the trial on its cluster, then stops the ledger the cluster's
    /// nodes verified against, whatever the run came to. The homes of a
    /// shared ledger decide no access once it stopped, so what a finished
    /// trial is inspected, exported and recollected from is kept beside them
    /// while it runs.
    async fn run_provisioned(
        &self,
        spec: &TrialSpec,
        cancel: CancellationToken,
        provisioned: ProvisionedCluster,
    ) -> TrialEvidence {
        let ProvisionedCluster {
            nodes,
            locator,
            workspace,
            ledger,
        } = provisioned;
        let shared = ledger.is_shared();
        let evidence = self
            .run_nodes(spec, cancel, nodes, locator, workspace, shared)
            .await;
        ledger.shutdown().await;
        if shared {
            persist_trial_evidence_sidecar(&spec.trial_dir, &evidence).await;
        }
        evidence
    }

    async fn run_nodes(
        &self,
        spec: &TrialSpec,
        cancel: CancellationToken,
        nodes: ProvisionedNodes,
        locator: TrialLocator,
        workspace: PathBuf,
        keep_sidecars: bool,
    ) -> TrialEvidence {
        let Some((evaluator, capability)) = self.evaluator.as_ref() else {
            close_provisioned(nodes).await;
            return infrastructure(
                &spec.trial_id,
                locator,
                &anyhow::anyhow!("evaluator signing identity is unavailable"),
            );
        };
        let (bound_spec, fixture, installed, cluster) = match nodes {
            ProvisionedNodes::ChildProcess {
                home_dirs,
                node_dids,
                installed,
                fixture,
                bound_spec,
            } => {
                let NodeBackend::ChildProcess { binary } = &self.backend else {
                    return infrastructure(
                        &spec.trial_id,
                        locator,
                        &anyhow::anyhow!("backend mismatch for child-process cluster"),
                    );
                };
                if self.container_spec.is_some() && bound_spec.oauth_broker_file.is_some() {
                    return infrastructure(
                        &spec.trial_id,
                        locator,
                        &anyhow::anyhow!(
                            "containerized child processes cannot reach the host loopback OAuth broker"
                        ),
                    );
                }
                let p2p_enabled = home_dirs.len() >= 2;
                let denied_read_paths = trial_denied_read_paths(
                    &self.runs_dir,
                    &spec.trial_dir,
                    bound_spec.oauth_broker_file.as_deref(),
                );
                let bash_mode = self.bash_mode_for(bound_spec.host_bash);
                let mut handles = Vec::with_capacity(home_dirs.len());
                for (dir, did) in home_dirs.into_iter().zip(node_dids) {
                    let mut config = ChildProcessConfig::new(
                        binary.clone(),
                        dir,
                        workspace.clone(),
                        did,
                        bash_mode,
                    );
                    config.denied_read_paths = denied_read_paths.clone();
                    config.p2p_enabled = p2p_enabled;
                    config.container = self.container_spec.clone();
                    config.oauth_broker_file = bound_spec.oauth_broker_file.clone();
                    match ChildProcessNodeControl::spawn(config).await {
                        Ok(control) => {
                            let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
                            handles.push(NodeHandle::new(endpoint, Box::new(control)));
                        }
                        Err(error) => {
                            for handle in handles {
                                let _ = handle.shutdown().await;
                            }
                            return infrastructure(&spec.trial_id, locator, &error.into());
                        }
                    }
                }
                let cluster = match self
                    .placement_for(spec)
                    .and_then(|placement| EvalCluster::new(handles, placement.scope))
                {
                    Ok(cluster) => cluster,
                    Err(error) => return infrastructure(&spec.trial_id, locator, &error.into()),
                };
                (bound_spec, fixture, installed, cluster)
            }
            ProvisionedNodes::InProcess {
                homes,
                installed,
                fixture,
                bound_spec,
            } => {
                let NodeBackend::InProcess { runtime_options } = &self.backend else {
                    for home in homes {
                        close(home).await;
                    }
                    return infrastructure(
                        &spec.trial_id,
                        locator,
                        &anyhow::anyhow!("backend mismatch for in-process cluster"),
                    );
                };
                let oauth_broker = match bound_spec
                    .oauth_broker_file
                    .as_deref()
                    .map(gents_inference::auth::credential::OAuthBrokerClient::from_file)
                    .transpose()
                    .map_err(anyhow::Error::from)
                {
                    Ok(broker) => broker,
                    Err(error) => {
                        for home in homes {
                            close(home).await;
                        }
                        return infrastructure(&spec.trial_id, locator, &error);
                    }
                };
                let mut handles = Vec::with_capacity(homes.len());
                let mut remaining = homes.into_iter();
                while let Some(home) = remaining.next() {
                    let (ready_tx, ready_rx) = watch::channel(None);
                    let mut options = (**runtime_options)
                        .clone()
                        .with_oauth_broker(oauth_broker.clone());
                    options.plugin_home = Some(home.path().to_path_buf());
                    options.runtime_snapshot_observer =
                        Some(Arc::new(EventSourcesReadyObserver(ready_tx)));
                    options.tool_ceiling = trial_tool_ceiling(
                        &workspace,
                        &self.runs_dir,
                        &spec.trial_dir,
                        bound_spec.host_bash,
                        self.isolation,
                        bound_spec.oauth_broker_file.as_deref(),
                    );
                    let restart_spec = InProcessNodeSpec {
                        home_dir: home.path().to_path_buf(),
                        runtime_options: options.clone(),
                    };
                    match boot_runtime(&home, home.node_identity.clone(), options).await {
                        Ok((runtime, _)) => {
                            let control = InProcessNodeControl::from_booted(
                                home,
                                runtime,
                                ready_rx,
                                Some(restart_spec),
                            );
                            let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
                            handles.push(NodeHandle::new(endpoint, Box::new(control)));
                        }
                        Err(error) => {
                            close(home).await;
                            for rest in remaining {
                                close(rest).await;
                            }
                            for handle in handles {
                                let _ = handle.shutdown().await;
                            }
                            return infrastructure(&spec.trial_id, locator, &error);
                        }
                    }
                }
                let cluster = match self
                    .placement_for(spec)
                    .and_then(|placement| EvalCluster::new(handles, placement.scope))
                {
                    Ok(cluster) => cluster,
                    Err(error) => return infrastructure(&spec.trial_id, locator, &error.into()),
                };
                (bound_spec, fixture, installed, cluster)
            }
        };

        if let Some(hook) = &self.on_cluster_ready {
            hook(&spec.trial_id, &cluster);
        }

        let tenant = match TenantHandle::from_cluster(
            &cluster,
            evaluator.clone(),
            capability.clone(),
            workspace,
        ) {
            Ok(tenant) => tenant,
            Err(error) => {
                super::shutdown_trial(&cluster, spec, &locator, None).await;
                return infrastructure(&spec.trial_id, locator, &error.into());
            }
        };

        let (Some(primary_installed), true) = (installed.first(), installed.len() == cluster.len())
        else {
            super::shutdown_trial(&cluster, spec, &locator, None).await;
            return infrastructure(
                &spec.trial_id,
                locator,
                &anyhow::anyhow!("provisioned cluster does not hold one install per node"),
            );
        };
        let peer_agent_dids: Vec<String> = installed[1..]
            .iter()
            .map(|installed| installed.agent_did.clone())
            .collect();
        let scopes: Vec<TrialScopeHandle> = cluster
            .nodes()
            .iter()
            .zip(&installed)
            .map(|(node, installed)| {
                TrialScopeHandle::new(TrialScope::from_installed(
                    node.did(),
                    &locator.session_id,
                    installed,
                ))
            })
            .collect();
        let scope = &scopes[0];
        let bindings = StageBindingStore::new(
            &spec.trial_dir,
            &spec.trial_id,
            &locator.trial_node_did,
            locator.peer_node_dids.clone(),
            &locator.session_id,
        );
        let env = StageEnv {
            agent_did: &primary_installed.agent_did,
            peer_agent_dids: &peer_agent_dids,
            cancel: &cancel,
            cluster: &cluster,
            tenant: &tenant,
            pooled_wave_concurrency: None,
            locator: &locator,
            scopes: &scopes,
            fixture: fixture.as_ref(),
            bindings: Some(&bindings),
            settle_quiet: SETTLE_QUIET,
        };
        let mut initial_snapshot = TrialEvidence::infrastructure(locator.clone());
        initial_snapshot.trial_scope = Some(scope.snapshot().to_record());
        spec.partial_evidence.store(initial_snapshot);

        let stages = observed_live(
            &bound_spec,
            tenant.primary_access(),
            &locator,
            scope,
            run_stages(&bound_spec, &env),
        )
        .await;

        let stage_requests: Vec<&str> = stages
            .iter()
            .filter_map(|stage| stage.request_id.as_deref())
            .collect();
        let final_scope_record = scope.snapshot().to_record();
        let mut partial_snapshot = TrialEvidence::new(
            locator.clone(),
            stages.clone(),
            crate::TrialUsage::default(),
            anchor(&stages),
        );
        partial_snapshot.trial_scope = Some(final_scope_record.clone());
        spec.partial_evidence.store(partial_snapshot);

        let rows = if cluster.nodes().iter().any(NodeHandle::is_running) {
            let fut = cluster_rows(&cluster, &tenant, &scopes);
            if cancel.is_cancelled() {
                nuclei::time::timeout(CANCEL_TEARDOWN_IO_BUDGET, fut)
                    .await
                    .ok()
            } else {
                Some(fut.await)
            }
        } else {
            None
        };
        if keep_sidecars && cluster.primary().is_running() {
            let precomputed_usage = rows.as_ref().and_then(|rows| {
                rows.as_ref().ok().map(|rows| {
                    crate::runner::embedded::transcript::token_usage_for_rows(
                        &rows.requests,
                        &rows.calls,
                    )
                })
            });
            let stage_request_ids: Vec<String> =
                stage_requests.iter().map(|id| (*id).to_owned()).collect();
            let fut = persist_trial_sidecars(
                &spec.trial_dir,
                tenant.primary_access(),
                &locator.trial_node_did,
                &locator.session_id,
                &stage_request_ids,
                &final_scope_record,
                precomputed_usage,
            );
            if cancel.is_cancelled() {
                let _ = nuclei::time::timeout(CANCEL_TEARDOWN_IO_BUDGET, fut).await;
            } else {
                fut.await;
            }
        }
        let budget = cancel.is_cancelled().then_some(CANCEL_SHUTDOWN_BUDGET);
        super::shutdown_trial(&cluster, spec, &locator, budget).await;

        let (usage, subject_usage) = match rows {
            Some(Ok(rows)) => (
                trial_charge(&rows).usage,
                subject_usage(&rows, &locator.session_id, &stage_requests),
            ),
            Some(Err(error)) => {
                tracing::warn!(
                    trial_id = %spec.trial_id,
                    error = %format!("{error:#}"),
                    "eval trial usage could not be read after stage execution; preserving stage evidence"
                );
                (crate::TrialUsage::default(), None)
            }
            None => (crate::TrialUsage::default(), None),
        };
        let anchor = anchor(&stages);
        let mut evidence = TrialEvidence::new(locator, stages, usage, anchor);
        evidence.subject_usage = subject_usage;
        evidence.usage.database_ms = cluster
            .nodes()
            .iter()
            .map(|node| node.control().database_ms())
            .sum();
        evidence.trial_scope = Some(final_scope_record);
        evidence
    }
}

/// The trial's rows on every running node of its cluster, each read within
/// that node's own scope.
async fn cluster_rows(
    cluster: &EvalCluster,
    tenant: &TenantHandle,
    scopes: &[TrialScopeHandle],
) -> Result<TrialRows> {
    let mut rows = TrialRows::default();
    for (index, (node, scope)) in cluster.nodes().iter().zip(scopes).enumerate() {
        if node.is_running() {
            rows.absorb(trial_rows(tenant.access(index)?, &scope.snapshot()).await?);
        }
    }
    Ok(rows)
}

async fn close_provisioned(nodes: ProvisionedNodes) {
    if let ProvisionedNodes::InProcess { homes, .. } = nodes {
        for home in homes {
            close(home).await;
        }
    }
}

impl TrialExecutor for HostDrivenExecutor {
    fn isolation(&self) -> Isolation {
        self.isolation
    }

    fn nodes_per_trial(&self) -> usize {
        self.placement.node_count()
    }

    fn supports_pooled(&self) -> bool {
        self.pooled_runner.is_some()
            && self.container_spec.is_none()
            && self.placement.node_count() == 1
    }

    fn uses_containerized_children(&self) -> bool {
        self.container_spec.is_some()
    }

    fn core_pack_archives(&self) -> gents::core_packs::Archives<'_> {
        self.core_pack_archives
    }

    fn begin_pooled_wave<'a>(&'a self, spec: &'a PooledWaveSpec) -> BoxFuture<'a, Result<String>> {
        Box::pin(async move {
            if !self.supports_pooled() {
                return Err(ClusterError::PooledProvisionerUnavailable.into());
            }
            let (provisioner, _) = self
                .pooled_runner
                .as_ref()
                .ok_or(ClusterError::PooledProvisionerUnavailable)?;
            let (evaluator, capability) = self
                .evaluator
                .as_ref()
                .context("pooled wave requires a held operator signing identity")?;
            let waves_root = self.runs_dir.join("_pooled_waves");
            let _install_permit = self
                .install_gate
                .acquire()
                .await
                .context("pooled wave bootstrap semaphore closed")?;
            let generation = match &self.backend {
                NodeBackend::ChildProcess { binary } => {
                    PooledServerGeneration::boot_child_process(
                        binary,
                        &waves_root,
                        spec,
                        evaluator.clone(),
                        capability.clone(),
                        provisioner.as_ref(),
                        self.core_pack_archives,
                        &self.edge,
                    )
                    .await?
                }
                NodeBackend::InProcess { runtime_options } => {
                    PooledServerGeneration::boot_in_process(
                        runtime_options,
                        &waves_root,
                        spec,
                        evaluator.clone(),
                        capability.clone(),
                        provisioner.as_ref(),
                        self.core_pack_archives,
                        &self.edge,
                    )
                    .await?
                }
            };
            let server_id = generation.server_id().to_owned();
            let generation = Arc::new(generation);
            {
                self.active_waves
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(spec.wave_id.clone(), generation);
                let mut trial_waves = self
                    .trial_waves
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for trial_id in &spec.co_tenants {
                    trial_waves.insert(trial_id.clone(), spec.wave_id.clone());
                }
            }
            Ok(server_id)
        })
    }

    fn finish_pooled_wave<'a>(
        &'a self,
        wave_id: &'a str,
        run_oracle: bool,
    ) -> BoxFuture<'a, Result<WaveOracleReport>> {
        Box::pin(async move {
            let (provisioner, oracle) = self
                .pooled_runner
                .as_ref()
                .ok_or(ClusterError::PooledProvisionerUnavailable)?;
            let generation = {
                self.trial_waves
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .retain(|_, assigned| assigned != wave_id);
                self.active_waves
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(wave_id)
            };
            let Some(generation) = generation else {
                return Ok(WaveOracleReport {
                    server_id: String::new(),
                    wave_id: wave_id.to_owned(),
                    probes_run: 0,
                    leaks: Vec::new(),
                });
            };
            generation
                .finish(provisioner.as_ref(), oracle.as_ref(), run_oracle)
                .await
        })
    }

    fn abort_pooled_wave(&self, wave_id: &str) {
        self.trial_waves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retain(|_, assigned| assigned != wave_id);
        let removed = self
            .active_waves
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(wave_id);
        drop(removed);
    }

    fn provider_answers<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match serde_json::from_value(spec.inference.backend.clone()) {
                Ok(backend) => {
                    gents_inference::backends::registry::backend_endpoint_answers(&backend).await
                }
                Err(error) => {
                    tracing::warn!(
                        %error,
                        trial_id = %spec.trial_id,
                        "eval trial backend document is invalid; its provider cannot be asked"
                    );
                    true
                }
            }
        })
    }

    fn provision<'a>(&'a self, spec: &'a TrialSpec) -> BoxFuture<'a, TrialLocator> {
        Box::pin(async move {
            if let Some(wave) = self.active_wave_for_trial(&spec.trial_id) {
                return match self.provision_pooled(spec, wave).await {
                    Ok(locator) => locator,
                    Err(error) => {
                        tracing::warn!(
                            error = %format!("{error:#}"),
                            trial_id = %spec.trial_id,
                            "pooled eval trial could not be leased"
                        );
                        unprovisioned()
                    }
                };
            }
            match self.provision_cluster(spec).await {
                Ok(locator) => locator,
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        trial_id = %spec.trial_id,
                        "eval trial cluster could not be provisioned"
                    );
                    unprovisioned()
                }
            }
        })
    }

    fn discard<'a>(&'a self, trial_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let discarded_pooled = self.provisioned_pooled().remove(trial_id);
            if let Some(discarded) = discarded_pooled {
                tracing::warn!(trial_id = %trial_id, "pooled eval trial discarded unrun");
                discarded.wave.register_leased(discarded.leased).await;
                return;
            }
            let discarded = self.provisioned().remove(trial_id);
            if let Some(discarded) = discarded {
                tracing::warn!(trial_id = %trial_id, "eval trial cluster discarded unrun");
                discarded.close().await;
            }
        })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let taken_pooled = self.provisioned_pooled().remove(&spec.trial_id);
            if let Some(provisioned) = taken_pooled {
                return self.run_pooled(spec, cancel, provisioned).await;
            }
            let taken = self.provisioned().remove(&spec.trial_id);
            let Some(provisioned) = taken else {
                tracing::warn!(
                    trial_id = %spec.trial_id,
                    "eval trial was never provisioned; no cluster to run it in"
                );
                return TrialEvidence::infrastructure(unprovisioned());
            };
            self.run_provisioned(spec, cancel, provisioned).await
        })
    }

    fn recollect<'a>(
        &'a self,
        at: &'a TrialLocator,
        captures: &'a [Capture],
    ) -> BoxFuture<'a, Option<TrialEvidence>> {
        Box::pin(async move {
            recollect_retained(
                &self.runs_dir,
                &self.edge,
                self.evaluator.as_ref(),
                at,
                captures,
            )
            .await
        })
    }
}

/// Parameters for [`boot_dedicated_child_cluster`].
pub struct BootClusterOptions<'a> {
    pub binary: &'a Path,
    pub base_dir: &'a Path,
    pub node_count: usize,
    pub spec: &'a TrialSpec,
    pub core_pack_archives: gents::core_packs::Archives<'a>,
    pub evaluator: Arc<dyn NodeIdentity>,
    pub capability: ClientSigningCapability,
    pub edge: &'a edge::Edge,
}

/// Boots a `K`-node dedicated child-process cluster with loopback PINC enabled
/// (`K >= 2`), installing `spec` on every peer through the canonical [`install`]
/// owner and returning the live [`EvalCluster`], authenticated [`TenantHandle`],
/// and [`TrialLocator`] for direct host-driven fault-injection and multi-node capture.
pub async fn boot_dedicated_child_cluster(
    options: BootClusterOptions<'_>,
) -> Result<(EvalCluster, TenantHandle, TrialLocator)> {
    let BootClusterOptions {
        binary,
        base_dir,
        node_count,
        spec,
        core_pack_archives,
        evaluator,
        capability,
        edge,
    } = options;
    Placement::dedicated_cluster(node_count).validate()?;
    let workspace = base_dir.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let mut handles = Vec::with_capacity(node_count);
    let mut node_dids = Vec::with_capacity(node_count);

    for index in 0..node_count {
        let home_dir = base_dir.join(format!("node-{index}"));
        let mut home = opened(edge, {
            let home_dir = home_dir.clone();
            move || async move { EmbeddedHome::create_retained(&home_dir).await }
        })
        .await?;
        let did = home.did().to_owned();
        home.set_evaluator(evaluator.clone(), capability.clone());
        install(
            spec,
            &home,
            &workspace,
            core_pack_archives,
            Isolation::Process,
        )
        .await?;
        close(home).await;
        gents_store::local::home::wait_for_store_release(&home_dir, &home_dir.join("data"))
            .await
            .context("waiting for trial home store lock release before spawning child server")?;
        let prep_dir = home_dir.clone();
        let prep_did = did.clone();
        let prep_workspace = workspace.clone();
        nuclei::task::spawn_blocking(move || {
            prepare_home_for_server(&prep_dir, &prep_did, &prep_workspace)
        })
        .await?;

        let mut config = ChildProcessConfig::new(
            binary.to_path_buf(),
            home_dir,
            workspace.clone(),
            did.clone(),
            ChildBashMode::Off,
        );
        config.p2p_enabled = true;
        match ChildProcessNodeControl::spawn(config).await {
            Ok(control) => {
                let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
                handles.push(NodeHandle::new(endpoint, Box::new(control)));
                node_dids.push(did);
            }
            Err(error) => {
                for handle in handles {
                    let _ = handle.shutdown().await;
                }
                return Err(error.into());
            }
        }
    }

    let cluster = EvalCluster::new(handles, Scope::Dedicated)?;
    let tenant = TenantHandle::from_cluster(&cluster, evaluator, capability, workspace)?;
    let locator = TrialLocator {
        trial_node_did: node_dids[0].clone(),
        peer_node_dids: node_dids[1..].to_vec(),
        session_id: uuid::Uuid::new_v4().to_string(),
        home_hint: None,
    };
    Ok((cluster, tenant, locator))
}

/// Keeps a finished trial's evidence beside its sidecars, for recollection
/// once the store it was read from is gone or decides no access.
async fn persist_trial_evidence_sidecar(trial_dir: &Path, evidence: &TrialEvidence) {
    let path = trial_dir.join(crate::runner::embedded::inspect::POOLED_EVIDENCE_FILE);
    let evidence = evidence.clone();
    nuclei::task::spawn_blocking(move || {
        if let Err(error) = crate::runner::files::write_json_atomically(&path, &evidence) {
            tracing::warn!(
                path = %path.display(),
                error = %format!("{error:#}"),
                "failed to persist trial evidence sidecar"
            );
        }
    })
    .await;
}

/// Keeps a trial's request lineage and provider transcript beside its home
/// while `access` still reads them: before a pooled wave wipes the shared
/// server store, or before a trial's shared ledger stops.
async fn persist_trial_sidecars(
    trial_dir: &Path,
    access: &gents_store::config_client::ConfigAccess,
    node_did: &str,
    session_id: &str,
    stage_request_ids: &[String],
    scope_record: &crate::runner::executor::TrialScopeRecord,
    precomputed_usage: Option<crate::runner::embedded::TokenUsage>,
) {
    match crate::runner::embedded::inspect::read_requests(access, node_did).await {
        Ok(requests) => {
            let path = trial_dir.join(crate::runner::embedded::inspect::POOLED_REQUESTS_FILE);
            nuclei::task::spawn_blocking(move || {
                if let Err(error) = crate::runner::files::write_json_atomically(&path, &requests) {
                    tracing::warn!(
                        path = %path.display(),
                        error = %format!("{error:#}"),
                        "failed to persist trial requests sidecar"
                    );
                }
            })
            .await;
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "failed to capture trial requests before teardown"
            );
        }
    }

    let options = crate::runner::embedded::TranscriptOptions {
        calls: crate::runner::embedded::TranscriptCalls::All,
        redaction: gents_observe::observe::adapter_projection::ProjectionRedactionMode::Full,
    };
    match crate::runner::embedded::transcript::export_trial_transcript_with_access(
        access,
        node_did,
        session_id,
        stage_request_ids,
        Some(scope_record),
        precomputed_usage,
        options,
    )
    .await
    {
        Ok(transcript) => {
            let path = trial_dir.join(crate::runner::embedded::inspect::POOLED_TRANSCRIPT_FILE);
            nuclei::task::spawn_blocking(move || {
                if let Err(error) =
                    crate::runner::files::write_compact_json_atomically(&path, &transcript)
                {
                    tracing::warn!(
                        path = %path.display(),
                        error = %format!("{error:#}"),
                        "failed to persist trial transcript sidecar"
                    );
                }
            })
            .await;
        }
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                "failed to capture trial transcript before teardown"
            );
        }
    }
}
