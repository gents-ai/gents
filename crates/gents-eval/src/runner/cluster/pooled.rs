use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use futures::future::BoxFuture;
use gents::DocumentRuntimeOptions;
use gents_documents::{apply_desired_state_plan, DesiredStateApplyDocument, DesiredStateApplyPlan};
use gents_store::collection::Collection;
use gents_store::config_client::{ClientSigningCapability, ConfigAccess, GraphqlEndpoint};
use gents_store::identity::{GrantSet, NodeIdentity, Recipient};
use nuclei::sync::watch;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::child_process::{
    prepare_home_for_server, ChildBashMode, ChildProcessConfig, ChildProcessNodeControl,
};
use super::eligibility::PooledWorkload;
use super::in_process::{EventSourcesReadyObserver, InProcessNodeControl, InProcessNodeSpec};
use super::{
    authenticated_graphql_access, ClusterError, EvalCluster, NodeControl, NodeHandle, Scope,
    TenantHandle,
};
use crate::runner::embedded::executor::wave_denied_read_paths;
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome};
use crate::runner::executor::TrialSpec;

/// Provenance recorded on every pooled trial's `TrialEvidence` and
/// `EvidenceRecord` (outside canonical evidence digests) for deterministic
/// flake replay.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PooledProvenance {
    pub server_id: String,
    pub wave_id: String,
    pub co_tenants: Vec<String>,
    pub pooled_workload: PooledWorkload,
}

/// Specification passed to [`crate::runner::TrialExecutor::begin_pooled_wave`].
#[derive(Clone, Debug)]
pub struct PooledWaveSpec {
    pub wave_id: String,
    pub co_tenants: Vec<String>,
    pub workloads: BTreeMap<String, PooledWorkload>,
    /// Frozen trial specifications belonging to this wave, used by
    /// [`PooledTenantProvisioner::prepare_wave_home`] to provision every
    /// tenant on the wave's bootstrap store before the shared server boots.
    pub trials: Vec<TrialSpec>,
    /// Canonical starter core packs shared read-only by every trial in this wave.
    pub core_packs: Vec<String>,
    /// Canonical enabled starter core packs shared by every trial in this wave.
    pub enabled_core_packs: Vec<String>,
    /// Maximum number of trials the runner may execute concurrently inside this wave.
    pub trial_concurrency: usize,
}

impl PooledWaveSpec {
    /// Effective concurrent trials this wave server must serve simultaneously.
    pub fn effective_concurrency(&self) -> usize {
        let tenants = self.trials.len().max(self.co_tenants.len()).max(1);
        if self.trial_concurrency == 0 {
            tenants
        } else {
            tenants.min(self.trial_concurrency).max(1)
        }
    }
}

/// One tenant leased on a shared pooled server generation for a single trial.
pub struct LeasedTenant {
    pub tenant_id: String,
    pub tenant_doc_id: String,
    pub trial_id: String,
    pub tenant: TenantHandle,
    pub agent_did: String,
    pub primary_agent_doc_id: Option<String>,
    pub installed_agent_dids: BTreeSet<String>,
    pub installed_trigger_ids: BTreeSet<String>,
    pub installed_session_ids: BTreeSet<String>,
    pub installed_request_ids: BTreeSet<String>,
    pub workspace_root: PathBuf,
    pub pooled_workload: PooledWorkload,
    /// Optional `@policy`-protected app collections created by this tenant so
    /// the after-wave oracle can probe sibling tenants against them.
    pub policy_app_collections: BTreeSet<String>,
    /// Known `_docID`s created by this tenant in `@policy`-protected app
    /// collections so the oracle can attribute leaked rows directly.
    pub policy_app_doc_ids: BTreeMap<String, BTreeSet<String>>,
}

/// Borrowed bootstrap context passed to [`PooledTenantProvisioner::prepare_wave_home`]
/// while the wave's local `EmbeddedHome` is open prior to booting the shared server.
pub struct WaveBootstrapContext<'a> {
    pub server_id: &'a str,
    pub wave_id: &'a str,
    pub home: &'a EmbeddedHome,
    pub node_did: &'a str,
    pub operator_identity: &'a Arc<dyn NodeIdentity>,
    pub operator_capability: &'a ClientSigningCapability,
    pub spec: &'a PooledWaveSpec,
    pub core_pack_archives: gents::core_packs::Archives<'a>,
}

/// Borrowed view of the live shared server backing a pooled wave.
pub struct SharedWaveServer<'a> {
    pub server_id: &'a str,
    pub wave_id: &'a str,
    pub cluster: &'a EvalCluster,
    pub node_did: &'a str,
    pub home_dir: &'a Path,
    pub operator_access: &'a ConfigAccess,
    pub operator_identity: &'a Arc<dyn NodeIdentity>,
    pub operator_capability: &'a ClientSigningCapability,
}

/// Provisioning seam for leasing and draining isolated tenants on a shared
/// pooled `gents runtime server` generation.
pub trait PooledTenantProvisioner: Send + Sync {
    /// Pre-provisions wave tenants on the local bootstrap store before the
    /// shared server boots. Defaults to a no-op for live-only provisioners.
    fn prepare_wave_home<'a>(
        &'a self,
        _ctx: &'a WaveBootstrapContext<'a>,
    ) -> BoxFuture<'a, Result<()>> {
        Box::pin(async move { Ok(()) })
    }

    fn lease_tenant<'a>(
        &'a self,
        server: &'a SharedWaveServer<'a>,
        spec: &'a TrialSpec,
        workload: PooledWorkload,
    ) -> BoxFuture<'a, Result<LeasedTenant>>;

    fn drain_tenant<'a>(
        &'a self,
        server: &'a SharedWaveServer<'a>,
        leased: &'a LeasedTenant,
    ) -> BoxFuture<'a, Result<()>>;

    /// Releases any cached per-wave state once the wave shuts down or aborts.
    fn cleanup_wave<'a>(&'a self, _wave_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {})
    }
}

/// One cross-tenant visibility or mutation leak observed by the after-wave
/// isolation oracle.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrossTenantLeak {
    pub server_id: String,
    pub wave_id: String,
    pub co_tenants: Vec<String>,
    pub probing_tenant_id: String,
    pub target_tenant_id: String,
    pub leaking_resource: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub doc_id: Option<String>,
    pub detail: String,
}

/// Result of running the after-wave cross-tenant ACP isolation oracle before
/// tearing down a pooled server generation.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaveOracleReport {
    pub server_id: String,
    pub wave_id: String,
    pub probes_run: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leaks: Vec<CrossTenantLeak>,
}

impl WaveOracleReport {
    pub fn passed(&self) -> bool {
        self.leaks.is_empty()
    }
}

/// Hook executed after all trials in a pooled wave finish and drain, BEFORE
/// the shared server generation shuts down.
pub trait WaveIsolationOracle: Send + Sync {
    fn verify_wave<'a>(
        &'a self,
        server: &'a SharedWaveServer<'a>,
        tenants: &'a [LeasedTenant],
        co_tenants: &'a [String],
    ) -> BoxFuture<'a, Result<WaveOracleReport>>;
}

/// One shared `gents runtime server` generation serving a conflict-free wave
/// of concurrent pooled trials, wiped cleanly on [`Self::finish`].
pub struct PooledServerGeneration {
    server_id: String,
    wave_id: String,
    co_tenants: Vec<String>,
    effective_concurrency: usize,
    workloads: BTreeMap<String, PooledWorkload>,
    home_dir: PathBuf,
    workspace_dir: PathBuf,
    cluster: EvalCluster,
    operator_access: ConfigAccess,
    operator_identity: Arc<dyn NodeIdentity>,
    operator_capability: ClientSigningCapability,
    leased_tenants: std::sync::Mutex<Vec<LeasedTenant>>,
    finished: std::sync::atomic::AtomicBool,
}

struct WaveBootParams<'a> {
    server_id: &'a str,
    runs_dir: &'a Path,
    home_dir: &'a Path,
    workspace_dir: &'a Path,
    spec: &'a PooledWaveSpec,
    operator_identity: Arc<dyn NodeIdentity>,
    operator_capability: ClientSigningCapability,
    provisioner: &'a dyn PooledTenantProvisioner,
    core_pack_archives: gents::core_packs::Archives<'a>,
    edge: &'a edge::Edge,
}

fn runs_dir_from_waves_root(waves_root: &Path) -> &Path {
    if waves_root
        .file_name()
        .is_some_and(|name| name == "_pooled_waves")
    {
        waves_root.parent().unwrap_or(waves_root)
    } else {
        waves_root
    }
}

impl PooledServerGeneration {
    /// Boots one fresh `gents runtime server` child process (`--bash-mode off`,
    /// `--p2p-transport none`) for a pooled wave.
    #[allow(clippy::too_many_arguments)]
    pub async fn boot_child_process(
        binary: &Path,
        waves_root: &Path,
        spec: &PooledWaveSpec,
        operator_identity: Arc<dyn NodeIdentity>,
        operator_capability: ClientSigningCapability,
        provisioner: &dyn PooledTenantProvisioner,
        core_pack_archives: gents::core_packs::Archives<'_>,
        edge: &edge::Edge,
    ) -> Result<Self> {
        let server_id = format!(
            "{}-{}",
            spec.wave_id,
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let home_dir = waves_root.join("homes").join(&server_id);
        let workspace_dir = waves_root.join("workspaces").join(&server_id);
        let runs_dir = runs_dir_from_waves_root(waves_root);
        let result = Self::boot_child_process_inner(
            binary,
            WaveBootParams {
                server_id: &server_id,
                runs_dir,
                home_dir: &home_dir,
                workspace_dir: &workspace_dir,
                spec,
                operator_identity,
                operator_capability,
                provisioner,
                core_pack_archives,
                edge,
            },
        )
        .await;
        if result.is_err() {
            provisioner.cleanup_wave(&spec.wave_id).await;
            nuclei::task::spawn_blocking(move || {
                cleanup_wave_dirs(&home_dir, &workspace_dir);
            })
            .await;
        }
        result
    }

    async fn boot_child_process_inner(binary: &Path, params: WaveBootParams<'_>) -> Result<Self> {
        let WaveBootParams {
            server_id,
            runs_dir,
            home_dir,
            workspace_dir,
            spec,
            operator_identity,
            operator_capability,
            provisioner,
            core_pack_archives,
            edge,
        } = params;
        let home_dir = home_dir.to_path_buf();
        let workspace_dir = workspace_dir.to_path_buf();
        let create_ws = workspace_dir.clone();
        nuclei::task::spawn_blocking(move || std::fs::create_dir_all(&create_ws))
            .await
            .with_context(|| format!("creating {}", workspace_dir.display()))?;

        let (home, node_did) = bootstrap_wave_home(
            &home_dir,
            &workspace_dir,
            operator_identity.clone(),
            operator_capability.clone(),
            edge,
        )
        .await?;
        let prep_result = provisioner
            .prepare_wave_home(&WaveBootstrapContext {
                server_id,
                wave_id: &spec.wave_id,
                home: &home,
                node_did: &node_did,
                operator_identity: &operator_identity,
                operator_capability: &operator_capability,
                spec,
                core_pack_archives,
            })
            .await;
        let shutdown_result = home.node.shutdown().await;
        drop(home);
        if let Err(error) = shutdown_result {
            tracing::warn!(
                server_id = %server_id,
                error = %gents_protocol::error_chain::ErrorChain(&error),
                "pooled wave bootstrap store close reported an error"
            );
        }
        prep_result?;
        gents_store::local::home::wait_for_store_release(&home_dir, &home_dir.join("data"))
            .await
            .context("waiting for pooled wave store lock release before spawning server")?;

        let prep_home = home_dir.clone();
        let prep_did = node_did.clone();
        let prep_ws = workspace_dir.clone();
        nuclei::task::spawn_blocking(move || {
            prepare_home_for_server(&prep_home, &prep_did, &prep_ws)
        })
        .await?;

        let mut config = ChildProcessConfig::new(
            binary.to_path_buf(),
            home_dir.clone(),
            workspace_dir.clone(),
            node_did.clone(),
            ChildBashMode::Off,
        );
        config.denied_read_paths =
            wave_denied_read_paths(runs_dir, &home_dir, &workspace_dir, &spec.trials);
        config.oauth_broker_file = wave_oauth_broker_file(&spec.trials)?;
        let control = ChildProcessNodeControl::spawn(config).await?;
        let graphql_url = control.graphql_url();
        let endpoint = GraphqlEndpoint::anonymous(graphql_url.clone());
        let cluster = EvalCluster::new(
            vec![NodeHandle::new(endpoint, Box::new(control))],
            Scope::Pooled,
        )?;
        let operator_access = authenticated_graphql_access(
            &graphql_url,
            operator_identity.did(),
            &operator_capability,
        )?;

        Ok(Self {
            server_id: server_id.to_owned(),
            wave_id: spec.wave_id.clone(),
            co_tenants: spec.co_tenants.clone(),
            effective_concurrency: spec.effective_concurrency(),
            workloads: spec.workloads.clone(),
            home_dir,
            workspace_dir,
            cluster,
            operator_access,
            operator_identity,
            operator_capability,
            leased_tenants: std::sync::Mutex::new(Vec::new()),
            finished: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Boots one fresh in-process runtime server (`BashMode::Off`) for a pooled wave.
    #[allow(clippy::too_many_arguments)]
    pub async fn boot_in_process(
        runtime_options: &DocumentRuntimeOptions,
        waves_root: &Path,
        spec: &PooledWaveSpec,
        operator_identity: Arc<dyn NodeIdentity>,
        operator_capability: ClientSigningCapability,
        provisioner: &dyn PooledTenantProvisioner,
        core_pack_archives: gents::core_packs::Archives<'_>,
        edge: &edge::Edge,
    ) -> Result<Self> {
        let server_id = format!(
            "{}-{}",
            spec.wave_id,
            &uuid::Uuid::new_v4().simple().to_string()[..8]
        );
        let home_dir = waves_root.join("homes").join(&server_id);
        let workspace_dir = waves_root.join("workspaces").join(&server_id);
        let runs_dir = runs_dir_from_waves_root(waves_root);
        let result = Self::boot_in_process_inner(
            runtime_options,
            WaveBootParams {
                server_id: &server_id,
                runs_dir,
                home_dir: &home_dir,
                workspace_dir: &workspace_dir,
                spec,
                operator_identity,
                operator_capability,
                provisioner,
                core_pack_archives,
                edge,
            },
        )
        .await;
        if result.is_err() {
            provisioner.cleanup_wave(&spec.wave_id).await;
            nuclei::task::spawn_blocking(move || {
                cleanup_wave_dirs(&home_dir, &workspace_dir);
            })
            .await;
        }
        result
    }

    async fn boot_in_process_inner(
        runtime_options: &DocumentRuntimeOptions,
        params: WaveBootParams<'_>,
    ) -> Result<Self> {
        let WaveBootParams {
            server_id,
            runs_dir,
            home_dir,
            workspace_dir,
            spec,
            operator_identity,
            operator_capability,
            provisioner,
            core_pack_archives,
            edge,
        } = params;
        let home_dir = home_dir.to_path_buf();
        let workspace_dir = workspace_dir.to_path_buf();
        let create_ws = workspace_dir.clone();
        nuclei::task::spawn_blocking(move || std::fs::create_dir_all(&create_ws))
            .await
            .with_context(|| format!("creating {}", workspace_dir.display()))?;

        let (home, node_did) = bootstrap_wave_home(
            &home_dir,
            &workspace_dir,
            operator_identity.clone(),
            operator_capability.clone(),
            edge,
        )
        .await?;
        if let Err(error) = provisioner
            .prepare_wave_home(&WaveBootstrapContext {
                server_id,
                wave_id: &spec.wave_id,
                home: &home,
                node_did: &node_did,
                operator_identity: &operator_identity,
                operator_capability: &operator_capability,
                spec,
                core_pack_archives,
            })
            .await
        {
            let _ = home.node.shutdown().await;
            return Err(error);
        }

        let (ready_tx, ready_rx) = watch::channel(None);
        let oauth_broker = wave_oauth_broker_file(&spec.trials)?
            .as_deref()
            .map(gents_inference::auth::credential::OAuthBrokerClient::from_file)
            .transpose()
            .context("loading pooled wave OAuth broker config")?;
        let mut options = runtime_options.clone().with_oauth_broker(oauth_broker);
        options.plugin_home = Some(home.path().to_path_buf());
        options.runtime_snapshot_observer = Some(Arc::new(EventSourcesReadyObserver(ready_tx)));
        options.tool_ceiling = gents_tools::surface::ToolCeiling::readwrite(&workspace_dir)
            .with_policy(
                gents_tools::surface::ToolPolicySurface::ceiling_with_host_modes(
                    gents_documents::FileToolMode::Off,
                    gents_documents::BashMode::Off,
                ),
            )
            .with_denied_read_paths(wave_denied_read_paths(
                runs_dir,
                &home_dir,
                &workspace_dir,
                &spec.trials,
            ));
        let restart_spec = InProcessNodeSpec {
            home_dir: home.path().to_path_buf(),
            runtime_options: options.clone(),
        };
        let (runtime, _) = match boot_runtime(&home, home.node_identity.clone(), options).await {
            Ok(booted) => booted,
            Err(error) => {
                let _ = home.node.shutdown().await;
                return Err(error);
            }
        };
        let control =
            InProcessNodeControl::from_booted(home, runtime, ready_rx, Some(restart_spec));
        let graphql_url = control.graphql_url();
        let endpoint = GraphqlEndpoint::anonymous(graphql_url.clone());
        let cluster = EvalCluster::new(
            vec![NodeHandle::new(endpoint, Box::new(control))],
            Scope::Pooled,
        )?;
        let operator_access = authenticated_graphql_access(
            &graphql_url,
            operator_identity.did(),
            &operator_capability,
        )?;

        Ok(Self {
            server_id: server_id.to_owned(),
            wave_id: spec.wave_id.clone(),
            co_tenants: spec.co_tenants.clone(),
            effective_concurrency: spec.effective_concurrency(),
            workloads: spec.workloads.clone(),
            home_dir,
            workspace_dir,
            cluster,
            operator_access,
            operator_identity,
            operator_capability,
            leased_tenants: std::sync::Mutex::new(Vec::new()),
            finished: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub fn server_id(&self) -> &str {
        &self.server_id
    }

    pub fn wave_id(&self) -> &str {
        &self.wave_id
    }

    pub fn effective_concurrency(&self) -> usize {
        self.effective_concurrency
    }

    pub fn cluster(&self) -> &EvalCluster {
        &self.cluster
    }

    pub fn shared_server(&self) -> SharedWaveServer<'_> {
        SharedWaveServer {
            server_id: &self.server_id,
            wave_id: &self.wave_id,
            cluster: &self.cluster,
            node_did: self.cluster.primary().did(),
            home_dir: &self.home_dir,
            operator_access: &self.operator_access,
            operator_identity: &self.operator_identity,
            operator_capability: &self.operator_capability,
        }
    }

    pub fn workload_for(&self, trial_id: &str) -> PooledWorkload {
        self.workloads
            .get(trial_id)
            .copied()
            .unwrap_or(PooledWorkload::DisjointPublicCollections)
    }

    pub fn provenance_for(&self, trial_id: &str) -> PooledProvenance {
        PooledProvenance {
            server_id: self.server_id.clone(),
            wave_id: self.wave_id.clone(),
            co_tenants: self.co_tenants.clone(),
            pooled_workload: self.workload_for(trial_id),
        }
    }

    pub fn register_leased_sync(&self, leased: LeasedTenant) {
        if self.finished.load(std::sync::atomic::Ordering::Acquire) {
            tracing::warn!(
                server_id = %self.server_id,
                wave_id = %self.wave_id,
                tenant_id = %leased.tenant_id,
                trial_id = %leased.trial_id,
                "pooled tenant registered after wave finish already drained leased tenants"
            );
            return;
        }
        self.leased_tenants
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(leased);
    }

    pub async fn register_leased(&self, leased: LeasedTenant) {
        self.register_leased_sync(leased);
    }

    /// Drains all leased tenants, runs the after-wave cross-tenant isolation
    /// oracle (when `run_oracle` is true), shuts down the shared server, and
    /// wipes the wave store directory so the next wave starts cleanly.
    pub async fn finish(
        &self,
        provisioner: &dyn PooledTenantProvisioner,
        oracle: &dyn WaveIsolationOracle,
        run_oracle: bool,
    ) -> Result<WaveOracleReport> {
        if self
            .finished
            .swap(true, std::sync::atomic::Ordering::AcqRel)
        {
            return Ok(WaveOracleReport {
                server_id: self.server_id.clone(),
                wave_id: self.wave_id.clone(),
                probes_run: 0,
                leaks: Vec::new(),
            });
        }
        let tenants = {
            let mut guard = self
                .leased_tenants
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            std::mem::take(&mut *guard)
        };
        let server = self.shared_server();
        for leased in &tenants {
            if let Err(error) = provisioner.drain_tenant(&server, leased).await {
                tracing::warn!(
                    server_id = %self.server_id,
                    wave_id = %self.wave_id,
                    tenant_id = %leased.tenant_id,
                    trial_id = %leased.trial_id,
                    error = %format!("{error:#}"),
                    "pooled tenant drain reported an error"
                );
            }
        }
        let oracle_result = if !run_oracle {
            Ok(WaveOracleReport {
                server_id: self.server_id.clone(),
                wave_id: self.wave_id.clone(),
                probes_run: 0,
                leaks: Vec::new(),
            })
        } else if self.cluster.primary().is_running() {
            oracle
                .verify_wave(&server, &tenants, &self.co_tenants)
                .await
        } else if tenants.is_empty() {
            Ok(WaveOracleReport {
                server_id: self.server_id.clone(),
                wave_id: self.wave_id.clone(),
                probes_run: 0,
                leaks: Vec::new(),
            })
        } else {
            Err(ClusterError::Control {
                node_did: self.cluster.primary().did().to_owned(),
                detail: format!(
                    "shared pooled server {} for wave {} stopped before the after-wave isolation oracle could verify {} leased tenant(s)",
                    self.server_id,
                    self.wave_id,
                    tenants.len()
                ),
            }
            .into())
        };

        if nuclei::time::timeout(std::time::Duration::from_secs(30), self.cluster.shutdown())
            .await
            .is_err()
        {
            tracing::warn!(
                server_id = %self.server_id,
                wave_id = %self.wave_id,
                "pooled wave cluster shutdown exceeded 30s budget; relying on Drop cleanup"
            );
        }
        provisioner.cleanup_wave(&self.wave_id).await;
        let home_dir = self.home_dir.clone();
        let workspace_dir = self.workspace_dir.clone();
        nuclei::task::spawn_blocking(move || {
            cleanup_wave_dirs(&home_dir, &workspace_dir);
        })
        .await;

        let report = oracle_result?;
        if !report.passed() {
            let summary = report
                .leaks
                .iter()
                .map(|leak| {
                    format!(
                        "{} -> {} on {} ({})",
                        leak.probing_tenant_id,
                        leak.target_tenant_id,
                        leak.leaking_resource,
                        leak.detail
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(ClusterError::CrossTenantLeak {
                server_id: self.server_id.clone(),
                wave_id: self.wave_id.clone(),
                co_tenants: self.co_tenants.clone(),
                leak_count: report.leaks.len(),
                detail: summary,
            }
            .into());
        }
        Ok(report)
    }
}

impl Drop for PooledServerGeneration {
    fn drop(&mut self) {
        if !self.finished.load(std::sync::atomic::Ordering::Acquire) {
            tracing::warn!(
                server_id = %self.server_id,
                wave_id = %self.wave_id,
                "PooledServerGeneration dropped without finish(); cluster Drop will terminate server and best-effort cleanup will remove wave dir"
            );
            cleanup_wave_dirs(&self.home_dir, &self.workspace_dir);
        }
    }
}

fn wave_oauth_broker_file(trials: &[TrialSpec]) -> Result<Option<PathBuf>> {
    let mut expected: Option<Option<&Path>> = None;
    for trial in trials {
        let current = trial.oauth_broker_file.as_deref();
        match expected {
            None => expected = Some(current),
            Some(prior) if prior == current => {}
            Some(prior) => {
                anyhow::bail!(
                    "pooled wave mixes incompatible OAuth broker scopes ({prior:?} vs {current:?})"
                );
            }
        }
    }
    Ok(expected.flatten().map(Path::to_path_buf))
}

fn cleanup_wave_dirs(home_dir: &Path, workspace_dir: &Path) {
    for dir in [home_dir, workspace_dir] {
        if dir.exists() {
            if let Err(error) = std::fs::remove_dir_all(dir) {
                tracing::warn!(
                    path = %dir.display(),
                    error = %error,
                    "pooled wave store cleanup reported an error"
                );
            }
        }
        if let Some(parent) = dir.parent() {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

async fn bootstrap_wave_home(
    home_dir: &Path,
    workspace_dir: &Path,
    operator_identity: Arc<dyn NodeIdentity>,
    operator_capability: ClientSigningCapability,
    edge: &edge::Edge,
) -> Result<(EmbeddedHome, String)> {
    let dir = home_dir.to_path_buf();
    let mut home = edge
        .spawn_pinned(move || async move { EmbeddedHome::create_retained(&dir).await })
        .within(std::time::Duration::MAX)
        .await
        .map_err(|error| anyhow::anyhow!("opening pooled wave home: {error}"))??;
    let node_did = home.did().to_owned();
    let operator_did = operator_identity.did().to_owned();
    home.set_evaluator(operator_identity, operator_capability);
    let schema_access = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(&node_did)?);
    GrantSet::for_recipient(Recipient::InitUser)
        .grant_direct(&schema_access, &::identity::Did::new(&operator_did)?)
        .await
        .context("granting wave operator household ownership")?;
    let access = home.client_access(&operator_did)?;
    let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
        collection: Collection::Node,
        add: json!({ "node_did": node_did }),
        update: json!({ "node_did": node_did }),
    }])?;
    access
        .transact_write("eval.pooled.bootstrap_node", |txn| {
            let plan = &plan;
            Box::pin(async move {
                apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
                .map(|_| ())
            })
        })
        .await
        .context("bootstrapping pooled wave Node document")?;
    let node_doc = access
        .transact_readonly("eval.pooled.node_doc", |txn| {
            let node_did = &node_did;
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    Collection::Node,
                    node_did,
                    node_did,
                )
                .await?
                .map(|(doc, _)| doc)
                .context("bootstrapped pooled wave Node document is unavailable")
            })
        })
        .await?;
    access
        .add_actor_relationship(
            "Node",
            &node_doc,
            "administrator",
            &::identity::Did::new(&operator_did)?,
        )
        .await
        .context("granting pooled wave operator node administration")?;
    let root = workspace_dir
        .to_str()
        .with_context(|| format!("{} is not UTF-8", workspace_dir.display()))?;
    gents_session::surface_root::root_publication::set_workspace_root_with_readers(
        &access,
        &node_did,
        root,
        None,
        true,
        &[],
    )
    .await
    .context("publishing pooled wave host workspace root with zero tenant readers")?;
    Ok((home, node_did))
}
