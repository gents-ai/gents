mod action;
pub(super) mod capture;
mod cluster_tokens;
pub(crate) use self::capture::{documents_capture_query, substitute_capture_references};
pub(super) mod evidence;
pub mod host_driven;
pub(crate) mod install;
pub(super) mod outcome;
pub mod pooled_provisioner;
mod root_grants;
pub(super) mod scope;
mod settle;
pub(crate) use self::settle::SETTLE_QUIET;
mod stage;
mod submit;
pub(super) mod usage;

use futures::future::BoxFuture;
use rapidhash::{HashMapExt, RapidHashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use nuclei::sync::watch;
use nuclei::sync::CancellationToken;

use self::capture::{
    run_captures_on_cluster, run_captures_with_access, CaptureBindings, NodeBindings,
};
use self::evidence::{anchor, session_requests_with_access, trial_usage_with_access};
pub use self::host_driven::{
    boot_dedicated_child_cluster, BootClusterOptions, ClusterReadyHook, HostDrivenExecutor,
    NodeBackend,
};
use self::install::install;
use self::outcome::{
    outcome_kind, stage_outcome, stated_provider_reason, targets_harness_inference,
    StageInferenceSnapshot,
};
pub use self::pooled_provisioner::MultiTenantProvisioner;
use self::scope::{TrialScope, TrialScopeHandle};
use self::stage::{run_stages, StageEnv};
use self::usage::{subject_usage, trial_charge, trial_rows};
use crate::runner::cluster::in_process::EventSourcesReadyObserver;
use crate::runner::cluster::topology::{admit_trial_nodes, TrialExecutorKind};
use crate::runner::cluster::{
    EvalCluster, InProcessNodeControl, InProcessNodeSpec, NodeControl as _, NodeHandle, Scope,
    StageBindingStore, TenantHandle,
};
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome};
use crate::runner::embedded::live::LiveObserver;
use crate::runner::embedded::observe::{
    classify_request_outcome, collect_request_evidence_with_access,
};
use crate::runner::executor::{
    Capture, Isolation, StageEvidence, TrialEvidence, TrialExecutor, TrialLocator, TrialSpec,
};
use crate::runner::harness::{self, server::FixtureServer};
use gents::DocumentRuntimeOptions;
use gents_documents::{BashMode, FileToolMode};
use gents_session::command_policy::CommandExecutionMode;
use gents_store::config_client::{ClientSigningCapability, ConfigAccess, GraphqlEndpoint};
use gents_store::identity::NodeIdentity;
use gents_tools::surface::{ToolCeiling, ToolPolicySurface};

const POLL: Duration = Duration::from_millis(250);
const LIVE_EVERY: Duration = Duration::from_secs(5);

pub struct EmbeddedExecutor {
    pub runtime_options: DocumentRuntimeOptions,
    pub runs_dir: PathBuf,
    edge: edge::Edge,
    provisioned: Mutex<RapidHashMap<String, Provisioned>>,
    trial_workspace: Option<PathBuf>,
    claimed_workspace_override: Mutex<Option<String>>,
    evaluator: Option<(
        Arc<dyn gents_store::identity::NodeIdentity>,
        gents_store::config_client::ClientSigningCapability,
    )>,
    core_pack_archives: gents::core_packs::Archives<'static>,
    isolation: Isolation,
    settle_quiet: Duration,
}

struct Provisioned {
    home: EmbeddedHome,
    locator: TrialLocator,
    workspace: PathBuf,
}

impl EmbeddedExecutor {
    /// `edge` drives trial homes, whose opening is not `Send`, on pinned worker threads.
    pub fn new(
        runtime_options: DocumentRuntimeOptions,
        runs_dir: PathBuf,
        edge: edge::Edge,
    ) -> Self {
        Self {
            runtime_options,
            runs_dir,
            edge,
            provisioned: Mutex::new(RapidHashMap::new()),
            trial_workspace: None,
            claimed_workspace_override: Mutex::new(None),
            evaluator: None,
            core_pack_archives: gents_core_packs::archives(),
            isolation: Isolation::Embedded,
            settle_quiet: SETTLE_QUIET,
        }
    }

    /// Counts a trial quiet once every request has stayed terminal for
    /// `quiet`, in place of the default window. `quiet` is non-zero and at
    /// most [`SETTLE_QUIET`], the window the harness validates stage deadlines
    /// against; a window below the event-source rescan interval does not
    /// observe a deferred fire.
    pub fn with_settle_quiet(mut self, quiet: Duration) -> Self {
        assert!(
            !quiet.is_zero() && quiet <= SETTLE_QUIET,
            "settle_quiet must be in (0, SETTLE_QUIET]"
        );
        self.settle_quiet = quiet;
        self
    }

    /// Installs a definition's core packs from `archives` instead of the ones
    /// this build carries.
    pub fn with_core_pack_archives(
        mut self,
        archives: gents::core_packs::Archives<'static>,
    ) -> Self {
        self.core_pack_archives = archives;
        self
    }

    /// Declare this process contained: see [`Isolation::Contained`].
    pub fn contained(mut self) -> Self {
        self.isolation = Isolation::Contained;
        self
    }

    /// Use `path` as the neutral workspace root for a single trial; any
    /// subsequent trial in the same executor stays isolated under its own
    /// `trial_dir/workspace`.
    pub fn with_trial_workspace(mut self, path: PathBuf) -> Self {
        if !path.as_os_str().is_empty() {
            self.trial_workspace = Some(path);
        }
        self
    }

    pub fn with_evaluator_identity(
        mut self,
        identity: Arc<dyn gents_store::identity::NodeIdentity>,
        capability: gents_store::config_client::ClientSigningCapability,
    ) -> Self {
        self.evaluator = Some((identity, capability));
        self
    }

    async fn provision_home(&self, spec: &TrialSpec) -> Result<TrialLocator> {
        admit_trial_nodes(spec.node_count, TrialExecutorKind::Embedded, false)?;
        let dir = spec.trial_dir.join("home");
        let mut home = opened(&self.edge, move || async move {
            EmbeddedHome::create_retained(&dir).await
        })
        .await?;
        if let Some((evaluator, capability)) = &self.evaluator {
            home.set_evaluator(evaluator.clone(), capability.clone());
        }
        let workspace = self.workspace_dir_for_trial(&spec.trial_id, &spec.trial_dir);
        if let Err(error) = std::fs::create_dir_all(&workspace) {
            close(home).await;
            return Err(error).with_context(|| format!("creating {}", workspace.display()));
        }
        let locator = TrialLocator {
            trial_node_did: home.did().to_string(),
            peer_node_dids: Vec::new(),
            session_id: uuid::Uuid::new_v4().to_string(),
            home_hint: spec
                .trial_dir
                .strip_prefix(&self.runs_dir)
                .ok()
                .and_then(Path::to_str)
                .map(ToOwned::to_owned),
        };
        let replaced = self.provisioned().insert(
            spec.trial_id.clone(),
            Provisioned {
                home,
                locator: locator.clone(),
                workspace,
            },
        );
        if let Some(replaced) = replaced {
            tracing::warn!(
                trial_id = %spec.trial_id,
                "eval trial was provisioned twice; the newer home replaces the older one"
            );
            close(replaced.home).await;
        }
        Ok(locator)
    }

    /// Callers take this guard in a `let` statement and drop it at the
    /// semicolon: holding it across an await would make the future `!Send`.
    fn provisioned(&self) -> std::sync::MutexGuard<'_, RapidHashMap<String, Provisioned>> {
        self.provisioned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub async fn discard(&self, trial_id: &str) {
        // A `let` statement, not an `if let`: on this edition an `if let`
        // scrutinee's temporaries live to the end of the whole expression, so
        // the guard would still be held across the shutdown below.
        let discarded = self.provisioned().remove(trial_id);
        if let Some(discarded) = discarded {
            tracing::warn!(trial_id = %trial_id, "eval trial home discarded unrun");
            close(discarded.home).await;
        }
    }

    async fn run(
        &self,
        spec: &TrialSpec,
        cancel: CancellationToken,
        home: EmbeddedHome,
        locator: TrialLocator,
        workspace: PathBuf,
    ) -> TrialEvidence {
        let (spec, fixture) = match harnessed(spec).await {
            Ok(harnessed) => harnessed,
            Err(error) => {
                close(home).await;
                return infrastructure(&spec.trial_id, locator, &error);
            }
        };
        let spec = &spec;
        let installed = match install(
            spec,
            &home,
            &workspace,
            self.core_pack_archives,
            self.isolation,
        )
        .await
        {
            Ok(installed) => installed,
            Err(error) => {
                close(home).await;
                return infrastructure(&spec.trial_id, locator, &error);
            }
        };
        let scope = TrialScopeHandle::new(TrialScope::from_installed(
            &locator.trial_node_did,
            &locator.session_id,
            &installed,
        ));
        let agent_did = installed.agent_did;
        let (event_sources_ready, ready) = watch::channel(None);
        let oauth_broker = match spec
            .oauth_broker_file
            .as_deref()
            .map(gents_inference::auth::credential::OAuthBrokerClient::from_file)
            .transpose()
            .map_err(anyhow::Error::from)
        {
            Ok(broker) => broker,
            Err(error) => {
                close(home).await;
                return infrastructure(&spec.trial_id, locator, &error);
            }
        };
        let mut options = self.runtime_options.clone().with_oauth_broker(oauth_broker);
        options.plugin_home = Some(home.path().to_path_buf());
        options.runtime_snapshot_observer =
            Some(Arc::new(EventSourcesReadyObserver(event_sources_ready)));
        options.tool_ceiling = trial_tool_ceiling(
            &workspace,
            &self.runs_dir,
            &spec.trial_dir,
            spec.host_bash,
            self.isolation,
            spec.oauth_broker_file.as_deref(),
        );
        let restart_spec = InProcessNodeSpec {
            home_dir: home.path().to_path_buf(),
            runtime_options: options.clone(),
        };
        let runtime = match boot_runtime(&home, home.node_identity.clone(), options).await {
            Ok((runtime, _)) => runtime,
            Err(error) => {
                close(home).await;
                return infrastructure(&spec.trial_id, locator, &error);
            }
        };
        let Some((evaluator, capability)) = self.evaluator.as_ref() else {
            let _ = runtime.shutdown().await;
            close(home).await;
            return infrastructure(
                &spec.trial_id,
                locator,
                &anyhow::anyhow!("evaluation requires the held client signing identity"),
            );
        };
        let control = InProcessNodeControl::from_booted(home, runtime, ready, Some(restart_spec));
        let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
        let cluster = match EvalCluster::new(
            vec![NodeHandle::new(endpoint, Box::new(control))],
            Scope::Dedicated,
        ) {
            Ok(cluster) => cluster,
            Err(error) => return infrastructure(&spec.trial_id, locator, &error.into()),
        };
        let tenant = match TenantHandle::from_cluster(
            &cluster,
            evaluator.clone(),
            capability.clone(),
            workspace,
        ) {
            Ok(tenant) => tenant,
            Err(error) => {
                shutdown_trial(&cluster, spec, &locator, None).await;
                return infrastructure(&spec.trial_id, locator, &error.into());
            }
        };
        let bindings = StageBindingStore::new(
            &spec.trial_dir,
            &spec.trial_id,
            &locator.trial_node_did,
            locator.peer_node_dids.clone(),
            &locator.session_id,
        );
        let environment = StageEnv {
            agent_did: &agent_did,
            peer_agent_dids: &[],
            cancel: &cancel,
            cluster: &cluster,
            tenant: &tenant,
            pooled_wave_concurrency: None,
            locator: &locator,
            scopes: std::slice::from_ref(&scope),
            fixture: fixture.as_ref(),
            bindings: Some(&bindings),
            settle_quiet: self.settle_quiet,
        };
        let stages = observed_live(
            spec,
            tenant.primary_access(),
            &locator,
            &scope,
            run_stages(spec, &environment),
        )
        .await;

        let stage_requests: Vec<&str> = stages
            .iter()
            .filter_map(|stage| stage.request_id.as_deref())
            .collect();
        for request_id in &stage_requests {
            scope.record_stage_request(request_id);
        }
        let final_scope = scope.snapshot();
        let rows = if cluster.primary().is_running() {
            Some(trial_rows(tenant.primary_access(), &final_scope).await)
        } else {
            None
        };
        shutdown_trial(&cluster, spec, &locator, None).await;
        let (usage, subject_usage) = match rows {
            Some(Ok(rows)) => (
                trial_charge(&rows).usage,
                subject_usage(&rows, &locator.session_id, &stage_requests),
            ),
            Some(Err(error)) => return infrastructure(&spec.trial_id, locator, &error),
            None => (crate::TrialUsage::default(), None),
        };
        let anchor = anchor(&stages);
        let mut evidence = TrialEvidence::new(locator, stages, usage, anchor);
        evidence.usage.database_ms = cluster.primary().control().database_ms();
        evidence.subject_usage = subject_usage;
        evidence.trial_scope = Some(final_scope.to_record());
        evidence
    }
}

/// Evaluates `captures` across an [`EvalCluster`] using `tenant`'s authenticated
/// per-node `ConfigAccess::Graphql` handles.
pub async fn capture_on_cluster(
    cluster: &EvalCluster,
    tenant: &TenantHandle,
    session_id: &str,
    captures: &[Capture],
) -> std::collections::BTreeMap<String, crate::runner::executor::CaptureResult> {
    run_captures_on_cluster(
        cluster,
        tenant,
        0,
        session_id,
        captures,
        NodeBindings::default(),
        CaptureBindings {
            evaluator_did: Some(tenant.user_did()),
            ..Default::default()
        },
    )
    .await
}

/// `spec` as its trial runs it, beside the fixture server it declares.
async fn harnessed(spec: &TrialSpec) -> Result<(TrialSpec, Option<FixtureServer>)> {
    let Some(fixture) = harness::trial_server(spec)? else {
        return Ok((harness::bound(spec, None), None));
    };
    let stages = spec
        .stages
        .iter()
        .map(|stage| stage.stage_id.clone())
        .collect();
    let server = FixtureServer::start(fixture, stages).await?;
    Ok((harness::bound(spec, Some(&server.url())), Some(server)))
}

#[cfg(any(test, feature = "test-fixtures"))]
pub struct InstalledSubject {
    pub home: EmbeddedHome,
    pub agent_did: String,
    pub evaluator_did: String,
    pub tool_ceiling: ToolCeiling,
}

/// Installs a subject exactly as a trial does before its first stage, for
/// tests above this crate that hold it to what a product home holds.
#[cfg(any(test, feature = "test-fixtures"))]
pub async fn install_subject_for_tests(
    pack_dir: &Path,
    agent_slot: &str,
    core_packs: &[String],
    enabled_core_packs: &[String],
    archives: gents::core_packs::Archives<'_>,
    host_bash: bool,
    isolation: Isolation,
) -> Result<InstalledSubject> {
    use crate::runner::executor::{InferenceBinding, TrialFixtures};
    use gents_pack::pack::digest_declared_assets;

    let (manifest, assets) = install::read_pack(pack_dir)?;
    let pack_digest = digest_declared_assets(&manifest, |path| {
        assets
            .get(path)
            .map(Vec::as_slice)
            .with_context(|| format!("pack has no asset {path:?}"))
    })?;
    let mut home = EmbeddedHome::create_temp("subject").await?;
    let evaluator = Arc::new(gents_store::identity::KeyIdentity::load_or_create(
        home.path().join("evaluator.key"),
        None,
    )?);
    let evaluator_did = gents_store::identity::NodeIdentity::did(evaluator.as_ref()).to_owned();
    let capability = evaluator.client_signing_capability()?;
    home.set_evaluator(evaluator, capability);
    let trial_dir = home.path().join("trial");
    let workspace = trial_dir.join("workspace");
    std::fs::create_dir_all(&workspace)?;
    let spec = TrialSpec {
        trial_id: "subject".to_owned(),
        pack_dir: pack_dir.to_owned(),
        pack_digest,
        agent_slot: agent_slot.to_owned(),
        evaluator_did: evaluator_did.clone(),
        inference: InferenceBinding {
            profile: serde_json::json!({
                "profile_id": "subject-profile",
                "backend_id": "subject-backend",
                "model_name": "subject-model",
            }),
            backend: serde_json::json!({
                "backend_id": "subject-backend",
                "name": "Subject backend",
                "provider_kind": "OpenAiCompatible",
                "endpoint": "http://127.0.0.1:1/v1",
                "auth": {"kind": "unauthenticated"},
            }),
            sampling: None,
            execution: None,
            retry_policy: None,
            seed: 0,
        },
        fixtures: TrialFixtures::default(),
        host_bash,
        core_packs: core_packs.to_vec(),
        enabled_core_packs: enabled_core_packs.to_vec(),
        inference_slots: Vec::new(),
        stages: Vec::new(),
        node_count: 1,
        trial_dir,
        oauth_broker_file: None,
        script_key: None,
        progress: Default::default(),
        review: Default::default(),
        partial_evidence: Default::default(),
    };
    let installed = install(&spec, &home, &workspace, archives, isolation).await?;
    Ok(InstalledSubject {
        tool_ceiling: trial_tool_ceiling(
            &workspace,
            home.path(),
            &spec.trial_dir,
            host_bash,
            isolation,
            None,
        ),
        home,
        agent_did: installed.agent_did,
        evaluator_did,
    })
}

fn base_denied_read_paths(runs_dir: &Path) -> Vec<PathBuf> {
    let runs_dir = std::path::absolute(runs_dir).unwrap_or_else(|_| runs_dir.to_path_buf());
    let mut denied = vec![
        PathBuf::from("/opt/gents/src"),
        PathBuf::from("/slot"),
        PathBuf::from("/overrides"),
        PathBuf::from("/launcher"),
        PathBuf::from("/etc/gents/eval-container"),
    ];
    if runs_dir.file_name().is_some_and(|name| name == "runs")
        && runs_dir
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|name| name == gents_store::local::home::EVAL_DIR_NAME)
    {
        if let Some(eval_home) = runs_dir.parent().and_then(Path::parent) {
            denied.push(eval_home.join("definitions"));
            denied.push(gents_store::local::home::default_data_dir(eval_home));
            denied.push(gents_store::local::home::keys_dir(eval_home));
            if let Ok(entries) = std::fs::read_dir(eval_home) {
                for entry in entries.flatten() {
                    let name = entry.file_name();
                    let Some(name) = name.to_str() else {
                        continue;
                    };
                    if name.starts_with("batch-")
                        || name.starts_with("divergences-")
                        || name.starts_with("subjects-")
                    {
                        denied.push(entry.path());
                    }
                }
            }
        }
    }
    denied
}

const RUN_PROTECTED_FILES: [&str; 4] = [
    crate::runner::DEFINITION_FILE,
    crate::runner::REPORT_FILE,
    "run.json",
    "progress.json",
];

async fn shutdown_trial(
    cluster: &EvalCluster,
    spec: &TrialSpec,
    locator: &TrialLocator,
    budget: Option<Duration>,
) {
    tracing::debug!(
        process_id = std::process::id(), trial_id = %spec.trial_id, node_did = %locator.trial_node_did,
        "eval trial runtime shutdown started"
    );
    if let Some(budget) = budget {
        if nuclei::time::timeout(budget, cluster.shutdown())
            .await
            .is_err()
        {
            tracing::warn!(
                trial_id = %spec.trial_id,
                "eval trial cluster shutdown exceeded cancel budget; dropping cluster to force cleanup"
            );
            return;
        }
    } else {
        cluster.shutdown().await;
    }

    tracing::debug!(
        process_id = std::process::id(), trial_id = %spec.trial_id, node_did = %locator.trial_node_did,
        "eval trial runtime shutdown finished"
    );
}

/// Paths the subject's sandboxed child processes must never read: the frozen
/// run definition and control files, the outer eval home's definitions, store,
/// keys, batch plans and prepared subjects, and the container's mounted eval
/// fixtures and control directories.
fn trial_denied_read_paths(
    runs_dir: &Path,
    trial_dir: &Path,
    oauth_broker_file: Option<&Path>,
) -> Vec<PathBuf> {
    let trial_dir = std::path::absolute(trial_dir).unwrap_or_else(|_| trial_dir.to_path_buf());
    let mut denied = base_denied_read_paths(runs_dir);
    if let Some(run_dir) = trial_dir.parent().and_then(Path::parent) {
        for name in RUN_PROTECTED_FILES {
            denied.push(run_dir.join(name));
        }
    }
    if let Some(broker_dir) = oauth_broker_file.and_then(Path::parent) {
        denied.push(std::path::absolute(broker_dir).unwrap_or_else(|_| broker_dir.to_path_buf()));
    }
    denied
}

/// Union of denied read paths for a shared pooled wave server serving trials
/// from one or more run directories. Protects the static container paths, the
/// outer eval home, all pooled wave homes (`_pooled_waves/homes`, covering both
/// this wave's and every concurrent/future sibling wave's node key and raw
/// store), and every participating run's directory, while keeping the wave's
/// own `workspace_dir` unblocked.
pub(crate) fn wave_denied_read_paths(
    runs_dir: &Path,
    home_dir: &Path,
    workspace_dir: &Path,
    trials: &[TrialSpec],
) -> Vec<PathBuf> {
    let abs_runs = std::path::absolute(runs_dir).unwrap_or_else(|_| runs_dir.to_path_buf());
    let abs_home = std::path::absolute(home_dir).unwrap_or_else(|_| home_dir.to_path_buf());
    let abs_workspace =
        std::path::absolute(workspace_dir).unwrap_or_else(|_| workspace_dir.to_path_buf());
    let mut denied: std::collections::BTreeSet<PathBuf> = base_denied_read_paths(runs_dir)
        .into_iter()
        .filter(|path| !abs_workspace.starts_with(path))
        .collect();

    let pooled_homes_dir = abs_runs.join("_pooled_waves").join("homes");
    if !abs_workspace.starts_with(&pooled_homes_dir) {
        denied.insert(pooled_homes_dir);
    }
    if !abs_workspace.starts_with(&abs_home) {
        denied.insert(abs_home);
    }

    for trial in trials {
        if let Some(broker_dir) = trial.oauth_broker_file.as_deref().and_then(Path::parent) {
            let abs_broker =
                std::path::absolute(broker_dir).unwrap_or_else(|_| broker_dir.to_path_buf());
            if !abs_workspace.starts_with(&abs_broker) {
                denied.insert(abs_broker);
            }
        }
        if trial.trial_dir.as_os_str().is_empty() {
            continue;
        }
        let trial_dir =
            std::path::absolute(&trial.trial_dir).unwrap_or_else(|_| trial.trial_dir.clone());
        let Some(run_dir) = trial_dir.parent().and_then(Path::parent) else {
            continue;
        };
        if !abs_workspace.starts_with(run_dir) {
            denied.insert(run_dir.to_path_buf());
        } else {
            for name in RUN_PROTECTED_FILES {
                denied.insert(run_dir.join(name));
            }
        }
    }
    denied.into_iter().collect()
}

/// The process ceiling of an embedded trial. Bash is capped at
/// `WorkspaceWrite`, so no grant an agent holds can write outside the trial
/// root. A contained trial's bash runs unsandboxed: the container is its
/// boundary instead.
fn trial_tool_ceiling(
    workspace: &Path,
    runs_dir: &Path,
    trial_dir: &Path,
    host_bash: bool,
    isolation: Isolation,
    oauth_broker_file: Option<&Path>,
) -> ToolCeiling {
    let mut policy = ToolPolicySurface::ceiling_with_host_modes(
        FileToolMode::ReadWrite,
        if host_bash {
            BashMode::Unrestricted
        } else {
            BashMode::Off
        },
    );
    if host_bash && isolation != Isolation::Contained {
        policy.bash.execution_mode = CommandExecutionMode::WorkspaceWrite;
    }
    ToolCeiling::readwrite(workspace)
        .with_policy(policy)
        .with_denied_read_paths(trial_denied_read_paths(
            runs_dir,
            trial_dir,
            oauth_broker_file,
        ))
}

pub(super) async fn observed_live<Stages>(
    spec: &TrialSpec,
    access: &ConfigAccess,
    locator: &TrialLocator,
    scope: &TrialScopeHandle,
    stages: Stages,
) -> Vec<StageEvidence>
where
    Stages: std::future::Future<Output = Vec<StageEvidence>>,
{
    if !spec.progress.attached() {
        return stages.await;
    }
    let observer = LiveObserver::new(access, &locator.trial_node_did, scope, &spec.stages).await;
    let report = || async {
        match observer.snapshot().await {
            Ok(snapshot) => spec.progress.live(snapshot),
            Err(error) => tracing::debug!(
                error = %format!("{error:#}"),
                trial_id = %spec.trial_id,
                "eval trial live snapshot was not read"
            ),
        }
    };
    // Joined, not selected: a slow read must never hold up the stages'
    // deadline and cancellation handling.
    let done = CancellationToken::new();
    let stages = async {
        let stages = stages.await;
        done.cancel();
        stages
    };
    let observe = async {
        let mut every = nuclei::time::interval(LIVE_EVERY);
        every.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
        loop {
            nuclei::select! {
                () = done.cancelled() => break,
                _ = every.tick() => report().await,
            }
        }
    };
    let (stages, ()) = nuclei::join!(stages, observe);
    report().await;
    stages
}

impl TrialExecutor for EmbeddedExecutor {
    fn isolation(&self) -> Isolation {
        self.isolation
    }

    fn core_pack_archives(&self) -> gents::core_packs::Archives<'_> {
        self.core_pack_archives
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
            match self.provision_home(spec).await {
                Ok(locator) => locator,
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        trial_id = %spec.trial_id,
                        "eval trial home could not be provisioned"
                    );
                    unprovisioned()
                }
            }
        })
    }

    fn discard<'a>(&'a self, trial_id: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            EmbeddedExecutor::discard(self, trial_id).await;
        })
    }

    fn execute<'a>(
        &'a self,
        spec: &'a TrialSpec,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, TrialEvidence> {
        Box::pin(async move {
            let taken = self.provisioned().remove(&spec.trial_id);
            let Some(Provisioned {
                home,
                locator,
                workspace,
            }) = taken
            else {
                tracing::warn!(
                    trial_id = %spec.trial_id,
                    "eval trial was never provisioned; no home to run it in"
                );
                return TrialEvidence::infrastructure(unprovisioned());
            };
            self.run(spec, cancel, home, locator, workspace).await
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

pub(super) async fn recollect_retained(
    runs_dir: &Path,
    edge: &edge::Edge,
    evaluator: Option<&(Arc<dyn NodeIdentity>, ClientSigningCapability)>,
    at: &TrialLocator,
    captures: &[Capture],
) -> Option<TrialEvidence> {
    let hint = at.home_hint.as_deref()?;
    let trial_dir = match super::inspect::retained_trial_dir(runs_dir, hint) {
        Ok(dir) => dir,
        Err(error) => {
            tracing::warn!(home_hint = hint, %error, "eval trial home hint is invalid");
            return None;
        }
    };
    let dir = trial_dir.join("home");
    if !dir.exists() {
        let pooled_path = trial_dir.join(super::inspect::POOLED_EVIDENCE_FILE);
        if pooled_path.exists() {
            return nuclei::task::spawn_blocking(move || {
                let bytes = std::fs::read(&pooled_path).ok()?;
                serde_json::from_slice::<TrialEvidence>(&bytes).ok()
            })
            .await;
        }
    }
    let workspace = trial_dir.join("workspace");
    let mut home = match opened(edge, move || async move {
        EmbeddedHome::open_retained(&dir).await
    })
    .await
    {
        Ok(home) => home,
        Err(error) => {
            tracing::warn!(
                error = %format!("{error:#}"),
                home = %trial_dir.display(),
                "eval trial home is no longer readable"
            );
            return None;
        }
    };
    let record = nuclei::task::spawn_blocking({
        let trial_dir = trial_dir.clone();
        move || crate::runner::read_evidence_record(&trial_dir)
    })
    .await;
    let Some(record) = record else {
        tracing::warn!(home = %trial_dir.display(), "eval trial evidence record is unavailable");
        close(home).await;
        return None;
    };
    let Some(evaluator_did) = record.evaluator_did.as_deref() else {
        tracing::warn!(home = %trial_dir.display(), "eval trial evaluator is unavailable");
        close(home).await;
        return None;
    };
    let Some((evaluator, capability)) = evaluator else {
        tracing::warn!(home = %trial_dir.display(), "eval trial evaluator signing identity is unavailable");
        close(home).await;
        return None;
    };
    home.set_evaluator(evaluator.clone(), capability.clone());
    let access = match home.client_access(evaluator_did) {
        Ok(access) => access,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "eval trial evaluator is unavailable");
            close(home).await;
            return None;
        }
    };
    let requests =
        match session_requests_with_access(&access, &at.trial_node_did, &at.session_id).await {
            Ok(requests) => requests,
            Err(error) => {
                tracing::warn!(
                    error = %format!("{error:#}"),
                    session_id = %at.session_id,
                    "eval trial session could not be read back"
                );
                close(home).await;
                return None;
            }
        };

    let subject = record.subject_agent.clone();
    let mut stages = Vec::new();
    for (index, request) in requests.into_iter().enumerate() {
        let evidence =
            match collect_request_evidence_with_access(&access, &request.request_id).await {
                Ok(evidence) => evidence,
                Err(error) => {
                    tracing::warn!(
                        error = %format!("{error:#}"),
                        request_id = %request.request_id,
                        "eval trial request evidence could not be collected"
                    );
                    close(home).await;
                    return None;
                }
            };
        let terminal_state = RequestLifecycleState::parse(&request.lifecycle_state)
            .ok()
            .filter(|state| state.is_terminal());
        let stated = stated_provider_reason(&evidence);
        let snapshot = StageInferenceSnapshot::from_evidence(&evidence);
        let harness_backend = record.harness_backend_id.as_deref().is_none_or(|id| {
            targets_harness_inference(id, record.harness_profile_id.as_deref(), &snapshot)
        });
        let outcome = stage_outcome(
            harness_backend,
            stated.is_some_and(|stated| stated.ended_by_backend),
            classify_request_outcome(terminal_state, false, &evidence).map(outcome_kind),
            stated.map(|stated| stated.reason),
            Some(&[]),
        );
        stages.push(StageEvidence {
            subject_agent: subject.clone(),
            prods: 0,
            stage_id: index.to_string(),
            request_id: Some(request.request_id.clone()),
            terminal_state,
            provider_reason: outcome.and_then(|(_, reason)| reason),
            failure_kind: outcome.map(|(kind, _)| kind),
            failure_detail: None,
            seed_drifted: false,
            cancelled: false,
            messages: evidence.messages,
            tool_calls: evidence.tool_calls,
            inference_calls: evidence.inference_calls,
            captures: run_captures_with_access(
                &access,
                &at.trial_node_did,
                &at.session_id,
                &workspace,
                captures,
                CaptureBindings {
                    subject: subject.as_ref(),
                    evaluator_did: Some(evaluator_did),
                    request_id: Some(&request.request_id),
                    ..Default::default()
                },
            )
            .await,
        });
    }
    let mut recollect_scope = TrialScope::from_record(
        &at.trial_node_did,
        &at.session_id,
        record.trial_scope.as_ref(),
    );
    if let Some(subject) = &subject {
        recollect_scope.agent_dids.insert(subject.agent_did.clone());
    }
    for stage in &stages {
        if let Some(request_id) = &stage.request_id {
            recollect_scope.stage_request_ids.insert(request_id.clone());
        }
    }
    let usage = trial_usage_with_access(&access, &recollect_scope).await;
    close(home).await;
    let usage = match usage {
        Ok(usage) => usage,
        Err(error) => {
            tracing::warn!(error = %format!("{error:#}"), "eval trial usage could not be collected");
            return None;
        }
    };
    let anchor = anchor(&stages);
    let mut evidence = TrialEvidence::new(at.clone(), stages, usage, anchor);
    evidence.trial_scope = Some(recollect_scope.to_record());
    Some(evidence)
}

/// Open a trial home from a `Send` future: `EmbeddedNode::build` is not `Send`,
/// so the open is polled on a pinned worker of `edge`.
async fn opened<Open, Opening>(edge: &edge::Edge, open: Open) -> Result<EmbeddedHome>
where
    Open: FnOnce() -> Opening + Send + 'static,
    Opening: std::future::Future<Output = Result<EmbeddedHome>> + 'static,
{
    edge.spawn_pinned(open)
        .within(Duration::MAX)
        .await
        .map_err(|error| anyhow::anyhow!("opening a trial home: {error}"))?
}

async fn close(home: EmbeddedHome) {
    if let Err(error) = home.node.shutdown().await {
        tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down trial node");
    }
}

impl EmbeddedExecutor {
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
                        trial_id = %trial_id,
                        owner = %owner,
                        override_dir = %override_dir.display(),
                        "trial workspace override is already claimed by another trial; isolating under trial_dir"
                    );
                }
            }
        }
        trial_dir.join("workspace")
    }
}

pub(super) fn unprovisioned() -> TrialLocator {
    TrialLocator {
        trial_node_did: "did:unprovisioned".to_string(),
        peer_node_dids: Vec::new(),
        session_id: String::new(),
        home_hint: None,
    }
}

pub(super) fn infrastructure(
    trial_id: &str,
    locator: TrialLocator,
    error: &anyhow::Error,
) -> TrialEvidence {
    tracing::warn!(
        error = %format!("{error:#}"),
        trial_id = %trial_id,
        "trial infrastructure failure"
    );
    TrialEvidence::infrastructure(locator)
}

#[cfg(test)]
mod tests;
