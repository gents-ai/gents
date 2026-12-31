use gents_service::args::{P2pTransportArg, ToolCeilingArg};
use gents_service::state::StoredInitConfig;
use gents_service::state::StoredRuntimeState;
use std::collections::BTreeSet;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use axum::{routing::get, Router};
use gents::defra_node::Node as EmbeddedNode;
use gents::{DocumentRuntimeOptions, Gents, ProcessLifecycleObserver, ProcessLifecycleState};
use gents_p2p::p2p_reconcile::intervals::P2pIntervals;
use gents_session::mcp::pool::McpPool;
use gents_store::local::storage_backend::StoreMemory;
use gents_store::{identity::KeyIdentity, identity::NodeIdentity};
use nuclei::sync::watch;
use serde_json::{json, Value};
use uuid::Uuid;

use crate::args::*;
use crate::defaults::*;
use crate::http::router::{
    EnrollmentHandles, RouterIdentity, RuntimeActivation, RuntimeActivationObservation,
    ServeLifecycleHandle, ToolSurface,
};
use crate::http::runtime_contract_router;
use crate::keychain_startup;
use crate::tool_ceiling::{format_tool_ceiling, host_tool_ceiling, parse_cli_tool_arg};
use gents_protocol::row::{
    project_node_readiness_summary, AgentReadinessState, NodeReadinessSummary,
    ProjectedNodeReadinessSummary,
};
use gents_service::home_state::default_data_dir;
use gents_service::home_state::default_key_path;
use gents_service::home_state::display_host;
use gents_service::home_state::read_init_config;
use gents_service::home_state::resolve_home_dir;
use gents_service::home_state::write_runtime_state;
use gents_service::keychain_wait::WaitEnd;
use gents_service::state::P2pAdmissionState;

mod home_watch;

pub struct CliReadyObserver {
    pub tx: watch::Sender<ProcessLifecycleState>,
}

impl ProcessLifecycleObserver for CliReadyObserver {
    fn on_process_state_change(&self, state: ProcessLifecycleState) {
        let _ = self.tx.send(state);
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RuntimeConfigurationObservation {
    generation: u64,
    fingerprint: String,
}

struct CliRuntimeSnapshotObserver {
    configuration_tx: watch::Sender<Option<RuntimeConfigurationObservation>>,
    activation_tx: watch::Sender<RuntimeActivationObservation>,
}

impl gents_automation::triggers::snapshot_observer::RuntimeSnapshotObserver
    for CliRuntimeSnapshotObserver
{
    fn on_event_sources_reconciled(
        &self,
        generation: u64,
        configuration_fingerprint: &str,
        result: Result<(), &str>,
    ) {
        let fingerprint = configuration_fingerprint.to_string();
        let owned_result = result.map_err(str::to_owned);
        self.activation_tx.send_if_modified(|observation| {
            if observation
                .event
                .as_ref()
                .is_some_and(|(prior_generation, _, _)| generation < *prior_generation)
            {
                return false;
            }
            observation.event = Some((generation, fingerprint.clone(), owned_result.clone()));
            true
        });
    }

    fn on_generation_published(
        &self,
        generation: u64,
        configuration_fingerprint: &str,
        _runnable_agent_dids: &[String],
    ) {
        self.configuration_tx
            .send_replace(Some(RuntimeConfigurationObservation {
                generation,
                fingerprint: configuration_fingerprint.to_string(),
            }));
    }

    fn on_router_generation_activated(&self, generation: u64, configuration_fingerprint: &str) {
        let fingerprint = configuration_fingerprint.to_string();
        self.activation_tx.send_if_modified(|observation| {
            if observation
                .router
                .as_ref()
                .is_some_and(|(prior_generation, _)| generation < *prior_generation)
            {
                return false;
            }
            observation.router = Some((generation, fingerprint.clone()));
            true
        });
    }
}

async fn wait_for_runtime_configuration(
    receiver: &mut watch::Receiver<Option<RuntimeConfigurationObservation>>,
    expected_fingerprint: Option<&str>,
) -> Result<RuntimeConfigurationObservation> {
    let wait = async {
        loop {
            if let Some(observation) = receiver.borrow_and_update().clone() {
                if expected_fingerprint.is_none_or(|expected| observation.fingerprint == expected) {
                    return Ok::<_, watch::error::RecvError>(observation);
                }
            }
            receiver.changed().await?;
        }
    };
    nuclei::time::timeout(Duration::from_secs(30), wait)
        .await
        .context("runtime did not publish the resolved post-apply configuration")?
        .context("runtime configuration observer closed")
}

fn runtime_exit_before_readiness<T>(result: Result<()>) -> Result<T> {
    match result {
        Ok(()) => anyhow::bail!("runtime stopped before durable readiness"),
        Err(error) => Err(error).context("runtime failed before durable readiness"),
    }
}

async fn await_startup_readiness<T, F>(
    runtime: &mut ServeRuntime,
    process: &mut watch::Receiver<ProcessLifecycleState>,
    readiness: F,
) -> Result<T>
where
    F: std::future::Future<Output = Result<T>>,
{
    let mut readiness = std::pin::pin!(readiness);
    loop {
        if matches!(
            *process.borrow_and_update(),
            ProcessLifecycleState::ShuttingDown | ProcessLifecycleState::Shutdown
        ) {
            return runtime_exit_before_readiness(runtime.join().await);
        }
        nuclei::select! {
            biased;
            result = runtime.join() => return runtime_exit_before_readiness(result),
            changed = process.changed() => {
                if changed.is_err() {
                    return runtime_exit_before_readiness(runtime.join().await);
                }
            }
            result = &mut readiness => return result,
        }
    }
}

async fn wait_for_live_node_readiness(
    graphql: &gents_store::config_client::GraphqlEndpoint,
    node_did: &str,
    fence: Option<&PostApplyReadinessFence>,
) -> Result<NodeReadinessSummary> {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let last_observation = match crate::readiness::load_live_node_readiness(
            graphql,
            node_did,
        )
        .await
        {
            Ok(row) => match project_node_readiness_summary(row.as_ref(), node_did) {
                ProjectedNodeReadinessSummary::Observed(summary)
                    if fence.is_none_or(|fence| fence.matches(&summary)) =>
                {
                    return Ok(summary);
                }
                ProjectedNodeReadinessSummary::Observed(summary) => format!(
                    "waiting for post-apply runtime projection (current generation={}, default={:?})",
                    summary.snapshot.active_generation, summary.snapshot.default_agent_did,
                ),
                ProjectedNodeReadinessSummary::Unknown(reason) => format!("{reason:?}"),
            },
            Err(error) => error.to_string(),
        };
        if Instant::now() >= deadline {
            anyhow::bail!(
                "runtime readiness never reached an admissible durable generation: \
                 {last_observation}"
            );
        }
        nuclei::time::sleep(Duration::from_millis(20)).await;
    }
}

struct PostApplyReadinessFence {
    expected_default_agent_did: String,
    expected_agent_dids: BTreeSet<String>,
}

impl PostApplyReadinessFence {
    fn matches(&self, summary: &NodeReadinessSummary) -> bool {
        summary.snapshot.default_agent_did == self.expected_default_agent_did
            && self.expected_agent_dids.iter().all(|expected| {
                summary
                    .snapshot
                    .agents
                    .iter()
                    .any(|entry| entry.agent_did == *expected)
            })
    }
}

struct AppliedPack {
    report: Value,
    expected_default_agent_did: String,
    expected_agent_dids: BTreeSet<String>,
}

/// The user identity remains in a short-lived client process. The daemon only
/// observes its public result and waits for runtime reconciliation.
async fn apply_pack_after_ready(
    node: Arc<EmbeddedNode>,
    graphql_url: &str,
    home_dir: &Path,
    root: &Path,
    prune: bool,
    inference_slots: &[String],
    client: &dyn ServeClient,
) -> Result<AppliedPack> {
    use gents_store::config_client::ConfigAccess;

    anyhow::ensure!(
        root.is_dir(),
        "--apply-root is not a directory: {}",
        root.display()
    );
    let owner = gents_service::home_state::read_init_config(home_dir)?
        .context("initialized home required for pack apply")?
        .node_did;
    let executable = std::env::current_exe().context("locating the gents client executable")?;
    let manifest_pack = root.join("manifest.json").is_file();
    let mut arguments = if manifest_pack {
        anyhow::ensure!(
            !prune,
            "--apply-prune applies to desired-state roots; pack installs prune their own documents"
        );
        vec![
            "pack".to_owned(),
            "install".to_owned(),
            root.to_string_lossy().into_owned(),
            "--overwrite".to_owned(),
            "--node-did".to_owned(),
            owner.clone(),
        ]
    } else {
        let mut arguments = vec![
            "config".to_owned(),
            "apply".to_owned(),
            "--root".to_owned(),
            root.to_string_lossy().into_owned(),
            "--bind-node-did".to_owned(),
            "home".to_owned(),
            "--force-rebind-concrete-did".to_owned(),
        ];
        if prune {
            arguments.push("--prune".to_owned());
        }
        arguments
    };
    arguments.extend([
        "--home".to_owned(),
        home_dir.to_string_lossy().into_owned(),
        "--graphql".to_owned(),
        graphql_url.to_owned(),
    ]);
    if manifest_pack {
        for binding in inference_slots {
            arguments.extend(["--inference-slot".to_owned(), binding.clone()]);
        }
    }
    let report = crate::cli_process::run_cli_json(&executable, &arguments).await?;
    let access = ConfigAccess::local(node.clone());
    let (expected_default_agent_did, expected_agent_dids) = if manifest_pack {
        let default_agent = gents_documents::load_default_agent_did(&node, &owner)
            .await?
            .context("initialized node has no default agent")?;
        let agents = report
            .pointer("/apply/agents")
            .and_then(Value::as_object)
            .context("pack client omitted installed agent identities")?
            .values()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_owned)
                    .context("pack client returned an invalid agent identity")
            })
            .collect::<Result<BTreeSet<_>>>()?;
        (default_agent, agents)
    } else {
        let bound = client.bound_root_agents(root, home_dir, &access).await?;
        let default_agent = match bound.default_agent {
            Some(selected) => selected,
            None => gents_documents::load_default_agent_did(&node, &owner)
                .await?
                .context("applied pack has no default agent")?,
        };
        (default_agent, bound.agents)
    };
    Ok(AppliedPack {
        report,
        expected_default_agent_did,
        expected_agent_dids,
    })
}

fn read_metrics_auth_token(env_name: &str) -> Result<String> {
    let token = std::env::var(env_name)
        .with_context(|| format!("reading metrics scrape token from {env_name}"))?;
    let token = token.trim();
    if token.is_empty() {
        anyhow::bail!("metrics scrape token in {env_name} is empty");
    }
    Ok(token.to_string())
}

pub struct BoundRootAgents {
    pub default_agent: Option<String>,
    pub agents: BTreeSet<String>,
}

#[async_trait::async_trait]
pub trait ServeClient: Send + Sync {
    fn report(&self, report: &Value) -> Result<()>;

    fn start_failure_hint(&self, home_dir: &Path) -> String;

    fn version(&self) -> crate::http::version::VersionResponse;

    fn host_executable(&self) -> Option<PathBuf>;

    async fn bound_root_agents(
        &self,
        root: &Path,
        home_dir: &Path,
        access: &gents_store::config_client::ConfigAccess,
    ) -> Result<BoundRootAgents>;
}

pub async fn serve(args: ServeArgs, edge: edge::Edge, client: Arc<dyn ServeClient>) -> Result<()> {
    serve_with_startup(args, edge, None, client).await
}

pub async fn serve_prepared(
    args: ServeArgs,
    edge: edge::Edge,
    startup: crate::prepare_runtime::PreparedStartup,
    client: Arc<dyn ServeClient>,
) -> Result<()> {
    serve_with_startup(args, edge, Some(startup), client).await
}

/// Regolith retains its OS store lock while closed engine handles remain.
/// The claim therefore outlives every node reference in the foreground scope,
/// including references that are not carried by ConfigAccess.
async fn serve_with_startup(
    args: ServeArgs,
    edge: edge::Edge,
    startup: Option<crate::prepare_runtime::PreparedStartup>,
    client: Arc<dyn ServeClient>,
) -> Result<()> {
    crate::http::version::install_version(client.version());
    let _keychain_prompt_guard =
        gents_service::process_resources::prevent_keychain_prompts(args.no_keychain_prompts)?;
    gents_service::process_resources::prepare()?;
    if startup.is_none() && args.system_log && args.data_dir.is_none() {
        gents_service::lifecycle::check_launch(
            &resolve_home_dir(args.home.as_deref()),
            gents_protocol::operations::service::ServiceLifecycleAction::Start,
        )
        .await?;
    }
    if keychain_startup::should_wait(startup.is_none(), args.no_keychain_prompts) {
        if let WaitEnd::Shutdown = keychain_startup::wait(&args).await? {
            return Ok(());
        }
    }
    gents_store::service::executable_build_id().await?;
    let mut store_lifetime = None;
    let outcome = serve_foreground(args, edge, startup, &mut store_lifetime, client).await;
    drop(store_lifetime);
    outcome
}

pub async fn wait_for_shutdown_signal() {
    #[cfg(unix)]
    {
        use nuclei::signal::unix::{signal, SignalKind};
        match signal(SignalKind::terminate()) {
            Ok(mut terminate) => {
                nuclei::select! {
                    _ = nuclei::signal::ctrl_c() => {}
                    _ = terminate.recv() => {}
                }
            }
            Err(error) => {
                tracing::warn!(%error, "failed to install SIGTERM handler; waiting for Ctrl-C");
                let _ = nuclei::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = nuclei::signal::ctrl_c().await;
    }
}

async fn preflight_embedded_http_bind(addr: SocketAddr) -> Result<()> {
    let listener = nuclei::net::TcpListener::bind(addr).await.with_context(|| {
        format!(
            "embedded HTTP listener cannot bind to {addr}; if another Gents runtime is serving there, stop it or pass --http-port"
        )
    })?;
    drop(listener);
    let (ip, port) = (addr.ip(), addr.port());
    let holder = nuclei::task::spawn_blocking(move || {
        gents_service::node_port::listener_answering(ip, port)
    })
    .await;
    if let Some(holder) = holder {
        anyhow::bail!(
            "embedded HTTP listener cannot use {addr}: another program accepts connections on {holder}; stop it or pass --http-port"
        );
    }
    Ok(())
}

fn embedded_http_probe_addr(addr: SocketAddr) -> SocketAddr {
    if !addr.ip().is_unspecified() {
        return addr;
    }

    match addr {
        SocketAddr::V4(addr) => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), addr.port()),
        SocketAddr::V6(addr) => SocketAddr::new(std::net::Ipv6Addr::LOCALHOST.into(), addr.port()),
    }
}

fn embedded_http_probe_router(path: &str, token: String) -> Router {
    Router::new().route(
        path,
        get(move || {
            let token = token.clone();
            async move { token }
        }),
    )
}

async fn wait_for_embedded_http_bind(
    addr: SocketAddr,
    path: &str,
    expected_token: &str,
) -> Result<()> {
    let probe_addr = embedded_http_probe_addr(addr);
    let url = format!("http://{probe_addr}{path}");
    let client = gents_protocol::graphql::http_client_builder()
        .and_then(|builder| {
            builder
                .no_proxy()
                .connect_timeout(Duration::from_millis(250))
                .timeout(Duration::from_millis(500))
                .build()
        })
        .context("building embedded HTTP readiness client")?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut last_error;

    loop {
        match client.get(&url).send().await {
            Ok(response) => {
                let status = response.status();
                let body = response
                    .text()
                    .await
                    .context("reading embedded HTTP readiness response")?;
                if status.is_success() && body == expected_token {
                    return Ok(());
                }
                anyhow::bail!(
                    "embedded HTTP listener at {addr} answered the instance-specific readiness \
                     probe with status {status} and an unexpected body; another service may own \
                     the configured address"
                );
            }
            Err(error) => last_error = error,
        }

        if Instant::now() >= deadline {
            anyhow::bail!(
                "embedded HTTP listener did not become ready at {addr} within 5 seconds: \
                 {last_error}"
            );
        }
        nuclei::time::sleep(Duration::from_millis(50)).await;
    }
}

#[cfg(feature = "test-fixtures")]
async fn stall_after_client_access(path: Option<&Path>) -> Result<()> {
    let Some(path) = path else {
        return Ok(());
    };
    nuclei::fs::File::open(path)
        .await
        .with_context(|| format!("opening the configured startup stall {}", path.display()))?;
    Ok(())
}

async fn read_boot_last_error(home_dir: &Path, user_home: Option<&Path>) -> Option<String> {
    if !gents_service::home_state::is_default_home(home_dir) {
        return None;
    }
    gents_service::repair::reason::read_last_error(user_home?, None).await
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct HostRecoveryFence {
    in_recovery_mode: bool,
    p2p_transport: P2pTransportArg,
    force_meta_only_tools: bool,
    allow_device_hub: bool,
    enable_mcp: bool,
    fenced_subsystems: Vec<String>,
}

fn resolve_host_recovery_fence(
    boot_posture: gents_service::boot_sentinel::BootPosture,
    args: &ServeArgs,
    network_settings: &gents_service::network_settings::NetworkSettings,
) -> HostRecoveryFence {
    let policy =
        gents_service::boot_sentinel::subsystem_policy(boot_posture, args.recovery_allow_p2p);
    let p2p_transport = if !policy.p2p_sync {
        P2pTransportArg::None
    } else {
        args.resolve_p2p_transport(network_settings, None)
    };
    HostRecoveryFence {
        in_recovery_mode: boot_posture.is_recovery(),
        p2p_transport,
        force_meta_only_tools: boot_posture.is_recovery(),
        allow_device_hub: policy.p2p_sync && !boot_posture.is_recovery(),
        enable_mcp: args.enable_mcp && policy.packs_plugins_mcp,
        fenced_subsystems: gents_service::boot_sentinel::fenced_subsystems_for_policy(policy),
    }
}

fn should_run_automatic_staged_migration(
    needs_staged_migration: bool,
    boot_posture: gents_service::boot_sentinel::BootPosture,
) -> Result<bool> {
    if !needs_staged_migration {
        return Ok(false);
    }
    match boot_posture {
        gents_service::boot_sentinel::BootPosture::Normal
        | gents_service::boot_sentinel::BootPosture::NormalTrial => Ok(true),
        gents_service::boot_sentinel::BootPosture::Recovery { .. } => anyhow::bail!(
            "automatic staged store migration is deferred in Recovery Mode so data/ is not \
             mutated automatically; inspect the store or run `gents runtime recovery promote` \
             and restart to run the migration"
        ),
    }
}

async fn serve_foreground(
    mut args: ServeArgs,
    executor: edge::Edge,
    mut startup: Option<crate::prepare_runtime::PreparedStartup>,
    store_lifetime: &mut Option<gents_store::config_client::ConfigAccess>,
    client: Arc<dyn ServeClient>,
) -> Result<()> {
    let serve_startup_started = Instant::now();
    let metrics_auth_token = args
        .metrics_auth_token_env
        .as_deref()
        .map(read_metrics_auth_token)
        .transpose()?;
    let stderr = gents_session::native_logging::Stderr::new(args.system_log);
    let home_dir = resolve_home_dir(args.home.as_deref());
    if !nuclei::fs::try_exists(&home_dir).await? {
        stderr.write(&format!("Error: {} does not exist", home_dir.display()));
        std::process::exit(gents_service::native_service::HOME_GONE_EXIT_CODE);
    }
    // A home whose identity can never own the node is refused from its
    // configuration alone, before any store is reserved or opened.
    gents_store::local::home::ensure_home_identity_can_serve(&home_dir)?;
    let init_config = read_init_config(&home_dir)?;
    if let Some(config) = init_config.as_ref() {
        gents_store::local::document_acp::ensure_home_opens(config)?;
    }
    let data_dir = args
        .data_dir
        .clone()
        .unwrap_or_else(|| default_data_dir(&home_dir));
    let needs_staged_migration =
        gents_store::local::store_migration::admit_startup_store(&data_dir)?;
    preflight_peer_keys(&home_dir, args.p2p_secret_key_path.as_deref())?;
    let prune_home = home_dir.clone();
    match nuclei::task::spawn_blocking(move || {
        gents_service::service_update::prune_stale_updates_on_startup(&prune_home)
    })
    .await
    {
        Ok(0) => {}
        Ok(pruned) => {
            tracing::info!(
                pruned,
                home = %home_dir.display(),
                "pruned stale service-update backup payloads on startup"
            );
        }
        Err(error) => {
            tracing::warn!(
                home = %home_dir.display(),
                error = %format!("{error:#}"),
                "could not prune stale service-update backup payloads on startup"
            );
        }
    }
    let watched_home = home_dir.clone();
    let (_held_home, home_identity) =
        nuclei::task::spawn_blocking(move || home_watch::hold_home(&watched_home)).await?;
    // Native supervisor respawns must obey the same reservation as desktop
    // preparation, before they can reopen a retiring store or claim work.
    let mut native_reservation = if startup.is_none() {
        Some(gents_store::local::home::reserve_runtime_startup(&home_dir).await?)
    } else {
        None
    };
    let store_open_started = Instant::now();
    // A previous runtime of this home that is still shutting down is awaited
    // for as long as its own shutdown may take.
    let store_lock = gents_store::local::home::acquire_store_at(
        &home_dir,
        &data_dir,
        gents::runtime::shutdown::agent_drain_budget()
            .saturating_add(gents::runtime::shutdown::node_close_budget()),
    )
    .await?;
    let (boot_id, boot_outcome, recovery_bundle_meta, recovery_bundle_path) = {
        let user_home = gents_service::native_service::user_home().ok();
        let last_error = read_boot_last_error(&home_dir, user_home.as_deref()).await;
        let sentinel_home = home_dir.clone();
        let runtime_version = client.version().version.to_owned();
        let explicit_recovery = args.recovery;
        let allow_p2p_in_recovery = args.recovery_allow_p2p;
        match nuclei::task::spawn_blocking(move || {
            let outcome = gents_service::boot_sentinel::record_boot_start_with_p2p(
                &sentinel_home,
                &runtime_version,
                explicit_recovery,
                allow_p2p_in_recovery,
                last_error.clone(),
            )?;
            let bundle = if outcome.recommended_posture.is_recovery() {
                match gents_service::boot_sentinel::write_recovery_bundle(
                    &sentinel_home,
                    &outcome,
                    allow_p2p_in_recovery,
                    None,
                    last_error,
                ) {
                    Ok((path, bundle)) => {
                        let file_name = path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or_default()
                            .to_owned();
                        Some((path, bundle.metadata(file_name)))
                    }
                    Err(error) => {
                        tracing::warn!(%error, "could not write initial recovery evidence bundle");
                        None
                    }
                }
            } else {
                None
            };
            Ok::<_, gents_service::boot_sentinel::BootSentinelError>((outcome, bundle))
        })
        .await
        {
            Ok((outcome, bundle)) => {
                if let Some(unclean) = outcome.recorded_unclean_exit.as_ref() {
                    tracing::warn!(
                        prior_boot_id = %unclean.boot_id,
                        prior_pid = unclean.pid,
                        prior_started_at = %unclean.started_at,
                        unclean_streak = outcome.history.unclean_streak,
                        recommended_posture = ?outcome.recommended_posture,
                        "detected unclean exit from previous runtime boot"
                    );
                }
                let boot_id = outcome.sentinel.boot_id.clone();
                let (bundle_path, bundle_meta) = match bundle {
                    Some((path, meta)) => (Some(path), Some(meta)),
                    None => (None, None),
                };
                (Some(boot_id), Some(outcome), bundle_meta, bundle_path)
            }
            Err(error) => {
                tracing::warn!(%error, "could not record runtime boot sentinel");
                (None, None, None, None)
            }
        }
    };
    let boot_posture = boot_outcome.as_ref().map_or(
        gents_service::boot_sentinel::BootPosture::Recovery {
            cause: if args.recovery {
                gents_service::boot_sentinel::RecoveryCause::Manual
            } else {
                gents_service::boot_sentinel::RecoveryCause::CrashLoop
            },
        },
        |outcome| outcome.recommended_posture,
    );
    let recovery_unclean_streak = boot_outcome
        .as_ref()
        .map_or(0, |outcome| outcome.history.unclean_streak);
    let backend_store_key =
        Arc::new(gents_store::local::store_key::open_home_store_key(&home_dir, &data_dir).await?);
    let node_name = args
        .node_name
        .clone()
        .or_else(|| init_config.as_ref().map(|config| config.node_name.clone()))
        .unwrap_or_else(|| DEFAULT_NODE_NAME.to_string());
    let preloaded_identity =
        if should_run_automatic_staged_migration(needs_staged_migration, boot_posture)? {
            let server_identity =
                resolve_server_identity(&args, init_config.as_ref(), &home_dir, &node_name)?;
            let migration_ctx = gents_store::local::store_migration::MigrationExecutionContext {
                store_key: Arc::clone(&backend_store_key),
                node_identity: Arc::clone(&server_identity.identity),
                user_custody_held: true,
                unreachable_owner_policy:
                    gents_store::local::store_migration::UnreachableOwnerPolicy::FailClosed,
            };
            if let Some(report) = gents_store::local::store_migration::execute_staged_migration(
                &data_dir,
                &store_lock,
                gents_store::local::store_migration::InvocationMode::AutomaticOnStart,
                &migration_ctx,
            )
            .await?
            {
                tracing::info!(
                    home = %home_dir.display(),
                    from_lineage = report.from_lineage,
                    to_lineage = report.to_lineage,
                    durable_docs = report.durable_docs_migrated,
                    extracted_attachments = report.extracted_attachments,
                    phase2_patches = report.phase2_patches_applied,
                    verify = ?report.verify_outcome,
                    "completed automatic staged store migration on startup"
                );
            }
            Some(server_identity)
        } else {
            None
        };
    let protected_backend = gents_store::local::backend_protection::ProtectedBackendStore::open(
        &data_dir,
        &backend_store_key,
        &store_lock,
    )
    .await?
    .with_shared_home(gents_shared_home::lifecycle());
    tracing::info!(
        stage = "store_open",
        elapsed_ms = u64::try_from(store_open_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "startup stage completed"
    );
    let network_settings = gents_service::network_settings::NetworkSettings::read(&home_dir)?;
    let recovery_fence = resolve_host_recovery_fence(boot_posture, &args, &network_settings);
    let in_recovery_mode = recovery_fence.in_recovery_mode;
    let recovery_fenced_subsystems = recovery_fence.fenced_subsystems.clone();
    if in_recovery_mode {
        tracing::warn!(
            posture = ?boot_posture,
            unclean_streak = recovery_unclean_streak,
            allow_p2p_in_recovery = args.recovery_allow_p2p,
            fenced_subsystems = ?recovery_fenced_subsystems,
            "starting gents runtime in fenced Recovery Mode"
        );
    }
    let p2p_transport = recovery_fence.p2p_transport;
    args.p2p_transport = Some(p2p_transport);
    args.fill_unset_network(&network_settings);
    let http_ip = args
        .http_addr
        .unwrap_or(gents_service::network_settings::DEFAULT_HTTP_ADDR);
    gents_service::network_settings::validate_http_bind(http_ip)?;
    let http_port = args
        .http_port
        .unwrap_or(gents_service::state::DEFAULT_HTTP_PORT);
    if args.http_port.is_none() && !gents_service::home_state::is_default_home(&home_dir) {
        tracing::warn!(
            home = %home_dir.display(),
            port = http_port,
            "serving a non-default home on port {http_port}, which the desktop app and the default CLI expect to belong to the default home; pass --http-port to serve this home on another port"
        );
    }
    let http_addr = SocketAddr::new(http_ip, http_port);
    if http_port == 0 {
        anyhow::bail!(
            "--http-port 0 is not supported: the embedded HTTP server does not expose its \
             ephemeral bound port; choose an explicit non-zero port"
        );
    }
    let graphql_url = format!(
        "http://{}:{}/api/v0/graphql",
        display_host(http_ip),
        http_port
    );
    let advertised_graphql_url = args.advertise_graphql_url.clone();
    if let (Some(explicit), Some(config)) = (args.node_name.as_deref(), init_config.as_ref()) {
        if explicit != config.node_name {
            anyhow::bail!(
                "--node-name {} does not match initialized home node {}",
                explicit,
                config.node_name
            );
        }
    }

    let local_hostname = gents_protocol::host::hostname()
        .map(|host| host.to_string_lossy().to_string())
        .unwrap_or_else(|_| "unknown".to_string());
    let server_identity = match preloaded_identity {
        Some(identity) => identity,
        None => resolve_server_identity(&args, init_config.as_ref(), &home_dir, &node_name)?,
    };
    let identity = server_identity.identity;
    let protected_backend = protected_backend
        .check_compatibility(&backend_store_key, args.transport_account.as_ref())
        .await?;
    {
        let reach_data_dir = data_dir.clone();
        let own_node = identity.did().to_owned();
        let reach = stated_reach(&args, p2p_transport);
        nuclei::task::spawn_blocking(move || {
            gents_shared_home::state_reach(&reach_data_dir, &own_node, reach)
        })
        .await?;
    }
    if args.keychain_startup_approval {
        drop(identity.sign(b"gents.runtime-key-unlock.v1").await?);
    }
    let _post_open_keychain_prompt_guard =
        gents_service::process_resources::prevent_keychain_prompts(args.keychain_startup_approval)?;
    let preflight_started = Instant::now();
    let protected_backend = protected_backend
        .preflight_with_account(
            &backend_store_key,
            &identity,
            init_config
                .as_ref()
                .map(|config| config.document_acp)
                .unwrap_or_default(),
            args.transport_account.as_ref(),
        )
        .await?
        .with_store_memory(store_memory(&args)?);
    tracing::info!(
        stage = "store_preflight_acp",
        elapsed_ms = u64::try_from(preflight_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "startup stage completed"
    );
    let (effective_tool_ceiling, effective_tool_root, tool_ceiling, effective_cli_tools) =
        if recovery_fence.force_meta_only_tools {
            (
                ToolCeilingArg::MetaOnly,
                None,
                gents_tools::surface::ToolCeiling::meta_only(),
                Vec::new(),
            )
        } else {
            let effective_tool_ceiling = args
                .tool_ceiling
                .or_else(|| init_config.as_ref().map(|config| config.tool_ceiling))
                .unwrap_or(ToolCeilingArg::MetaOnly);
            let configured_tool_root = args.tool_root.clone().or_else(|| {
                init_config
                    .as_ref()
                    .and_then(|config| config.tool_root.as_ref().map(PathBuf::from))
            });
            let effective_tool_root = match (effective_tool_ceiling, configured_tool_root) {
                (ToolCeilingArg::Readonly, None) => Some(resolve_default_tool_root(None)?),
                (_, root) => root,
            };
            let mut tool_ceiling =
                host_tool_ceiling(effective_tool_ceiling, effective_tool_root.as_deref())?;
            if args.enable_lsp {
                tool_ceiling = tool_ceiling.with_lsp(true);
            }
            if let Some(bash_mode) = args.bash_mode {
                tool_ceiling = clamp_tool_ceiling_bash(tool_ceiling, bash_mode);
            }
            if !args.deny_read_paths.is_empty() {
                tool_ceiling =
                    tool_ceiling.with_denied_read_paths(args.deny_read_paths.iter().cloned());
            }
            tool_ceiling = tool_ceiling.with_command_timeout_secs(args.command_timeout_secs);
            if let Some(max_secs) = args.command_timeout_max_secs {
                tool_ceiling = tool_ceiling.with_command_timeout_max_secs(max_secs);
            }
            let effective_command_timeout_max_secs = args
                .command_timeout_max_secs
                .unwrap_or(args.command_timeout_secs)
                .max(args.command_timeout_secs)
                .max(1);
            tracing::info!(
                command_timeout_secs = args.command_timeout_secs.max(1),
                command_timeout_max_secs = effective_command_timeout_max_secs,
                "configured foreground command timeout default and ceiling"
            );
            for cli_tool_arg in &args.cli_tools {
                tool_ceiling = tool_ceiling.with_cli_tool(parse_cli_tool_arg(cli_tool_arg)?);
            }
            (
                effective_tool_ceiling,
                effective_tool_root,
                tool_ceiling,
                args.cli_tools.clone(),
            )
        };

    let own_hub_member = if recovery_fence.allow_device_hub
        && args.always_on.is_some()
        && p2p_transport != P2pTransportArg::None
    {
        let path = server_p2p_key_path(&home_dir, &args)?;
        Some(gents_shared_home::device_hub::device_peer_id(&executor, &path).await?)
    } else {
        None
    };
    let device_hub = match args.always_on.filter(|_| recovery_fence.allow_device_hub) {
        Some(bind) => Some(
            gents_shared_home::device_hub::run_device_hub(
                &executor,
                &home_dir.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME),
                bind,
                own_hub_member.iter().cloned(),
            )
            .await?,
        ),
        None => None,
    };
    let listed_hubs = shared_home_hubs(&data_dir, identity.did(), device_hub.as_ref()).await?;
    let p2p_config = resolve_server_p2p_config(&home_dir, &args, p2p_transport, &listed_hubs)?;
    if let Some(config) = p2p_config.as_ref() {
        log_p2p_admission_config(config);
    }
    let p2p_admission_state = p2p_config.as_ref().map(p2p_admission_state);
    let p2p_admission = p2p_admission_state.as_ref().map(P2pAdmissionState::to_json);
    let backend_health = gents_inference::backends::health::BackendHealthMap::new();
    preflight_embedded_http_bind(http_addr).await?;
    let metrics_listener = match args.metrics_addr {
        Some(addr) => Some(
            crate::http::metrics_scrape::MetricsScrapeListener::bind(addr, metrics_auth_token)
                .await?,
        ),
        None => None,
    };
    let bind_probe_token = Uuid::new_v4().simple().to_string();
    let bind_probe_path = format!("/_gents/http-bind/{}", Uuid::new_v4().simple());
    let enrollment_offer_issuer = crate::http::enrollment::empty_issuer_handle();
    let enrollment_decisions = crate::http::enrollment::empty_decision_service_handle();
    let activation_runtime = Arc::new(nuclei::sync::OnceCell::new());
    let mcp_options =
        recovery_fence
            .enable_mcp
            .then(|| crate::http::mcp_server::McpServiceOptions {
                scope: if args.mcp_query_collections.is_empty() {
                    gents_session::defra_tools::defra_query::CollectionScope::all()
                } else {
                    gents_session::defra_tools::defra_query::CollectionScope::restricted(
                        args.mcp_query_collections.clone(),
                    )
                },
                write_collections: args.mcp_write_collections.iter().cloned().collect(),
            });
    let (activation_tx, activation_rx) = watch::channel(RuntimeActivationObservation::default());
    let mut event_sources_rx = activation_rx.clone();
    let replicated_schema = Arc::new(nuclei::sync::OnceCell::new());
    let serve_lifecycle = ServeLifecycleHandle::default();
    let runtime_graphql = gents_store::config_client::GraphqlEndpoint::as_principal(
        graphql_url.clone(),
        identity.did(),
    )
    .with_client_signing_capability(identity.client_signing_capability()?)?;
    let runtime_routers = runtime_contract_router(
        RouterIdentity {
            advertised_graphql: advertised_graphql_url.clone(),
            graphql: graphql_url.clone(),
            p2p_graphql: runtime_graphql.clone(),
            node_name: node_name.clone(),
            node_did: identity.did().to_string(),
            node_identity: Some(identity.clone()),
            document_acp: init_config
                .as_ref()
                .map(|config| config.document_acp)
                .unwrap_or_default(),
        },
        ToolSurface {
            tool_ceiling: format_tool_ceiling(effective_tool_ceiling).to_string(),
            tool_root: effective_tool_root
                .as_deref()
                .map(|root| {
                    gents_session::workspace::root_resolution::resolve_configured_tool_root(root)
                        .map(|resolved| resolved.to_string_lossy().into_owned())
                        .map_err(|error| {
                            format!("tool root {} does not resolve: {error:#}", root.display())
                        })
                })
                .transpose(),
            cli_tools: effective_cli_tools,
            home: Some(home_dir.to_string_lossy().into_owned()),
            store_dir: Some(data_dir.clone()),
            mcp: mcp_options,
        },
        EnrollmentHandles {
            offer_issuer: enrollment_offer_issuer.clone(),
            decisions: enrollment_decisions.clone(),
            p2p_admission: p2p_admission_state.clone(),
        },
        RuntimeActivation {
            runtime: activation_runtime.clone(),
            observation: activation_rx,
            replicated_schema: replicated_schema.clone(),
            serve_lifecycle: serve_lifecycle.clone(),
        },
        Some(backend_health.clone()),
        args.pack_watch_limit,
    );
    let observation_node = runtime_routers.scrape_state.observation_node.clone();
    let eval_supervisor = runtime_routers.scrape_state.eval_supervisor.clone();
    eval_supervisor.set_edge(executor.clone());
    let scrape_state = runtime_routers.scrape_state;
    scrape_state.set_recovery_status(crate::http::router::RecoveryRuntimeStatus {
        posture: boot_posture,
        in_recovery_mode,
        fenced_subsystems: recovery_fenced_subsystems.clone(),
        allow_p2p_in_recovery: boot_outcome
            .as_ref()
            .map_or(in_recovery_mode && args.recovery_allow_p2p, |outcome| {
                outcome.sentinel.allow_p2p_in_recovery
            }),
        unclean_streak: recovery_unclean_streak,
        latest_bundle: recovery_bundle_meta,
    });
    let recovery_status_state = scrape_state.clone();
    let owner_staged = gents_store::config_client::OwnerStagedRoute::new();
    let extra_routes = runtime_routers.contract.merge(
        embedded_http_probe_router(&bind_probe_path, bind_probe_token.clone())
            .merge(crate::http::explorer::explorer_router())
            .merge(owner_staged.router()),
    );
    let client_access_ready = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Some(node_identity_did) = server_identity.node_identity_did.as_deref() {
        anyhow::ensure!(
            gents_store::identity::can_mint_defradb_bearer(node_identity_did),
            "identity {node_identity_did} has no exportable private key, so it cannot own the served node's access control; re-initialize the home with a file or macOS keychain identity to serve it"
        );
    }
    let runtime = ServeRuntime::new(executor.clone()).with_eval_supervisor(eval_supervisor);
    let authority = crate::http::access::HttpAuthority::for_endpoint(&graphql_url)
        .with_advertised_endpoint(advertised_graphql_url.as_deref())
        .with_startup_gate(client_access_ready.clone(), bind_probe_path.clone());
    let streams =
        crate::http::shutdown_streams::ShutdownStreams::new(runtime.shutdown_tx.subscribe());
    let stream_members = streams.clone();
    let edge = gents_store::local::document_acp::HttpEdge::new(
        init_config
            .as_ref()
            .map(|config| config.document_acp)
            .unwrap_or_default(),
        identity.did(),
    );
    let fence_route = owner_staged.clone();
    let router_transform: Arc<dyn Fn(axum::Router) -> axum::Router + Send + Sync> =
        Arc::new(move |router| {
            crate::http::gzip_requests::wrap(authority.wrap(streams.wrap(edge.wrap(
                fence_route.wrap_relationship_fence(crate::http::p2p_connect::wrap(router)),
            ))))
        });
    let make_http_config: gents::runtime::node_start::HttpConfigFactory = Box::new(move || {
        defra_node::HttpConfig::with_addr(http_addr)
            .with_authenticated_routes(extra_routes.clone())
            .with_router_transform(router_transform.clone())
    });
    anyhow::ensure!(
        server_identity.node_identity_did.as_deref() == Some(identity.did()),
        "runtime identity does not match the protected store identity"
    );
    let node_start_started = Instant::now();
    let (node, backend_admission) = gents::runtime::node_start::start_node(
        protected_backend.with_edge(executor.clone()),
        &backend_store_key,
        identity.clone(),
        Some(make_http_config),
        p2p_config,
        tool_ceiling.clone(),
        &home_dir,
    )
    .await
    .context("building protected embedded DefraDB node")?;
    tracing::info!(
        stage = "node_start",
        elapsed_ms = u64::try_from(node_start_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "startup stage completed"
    );
    let _ = observation_node.set(node.clone());
    {
        /* subscription events reach only subscribers that still hold node
        read permission */
        let checked = node.clone();
        stream_members.admit_members_with(Arc::new(move |did: String| {
            let node = checked.clone();
            Box::pin(async move {
                use crate::http::shutdown_streams::PermissionRead;
                match gents_store::config_client::holds_node_read(&node, &did).await {
                    Ok(true) => PermissionRead::Held,
                    Ok(false) => PermissionRead::Lost,
                    Err(error) => {
                        tracing::warn!(%error, "a subscriber's node read permission could not be read");
                        PermissionRead::Unreadable
                    }
                }
            })
        }));
    }
    let store_access = match gents_store::config_client::ConfigAccess::claimed_local(
        node.clone(),
        store_lock,
    ) {
        Ok(access) => access,
        Err(error) => {
            if let Err(shutdown_error) = node.shutdown().await {
                tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&shutdown_error), "failed to shut down embedded node after startup failure");
            }
            return Err(error.into());
        }
    };
    *store_lifetime = Some(store_access.clone());
    let mut runtime = runtime.retain_shutdown_owner(node.clone(), store_access.clone());
    #[cfg(feature = "vera")]
    if let Some(hub) = device_hub {
        runtime.hub_watch = Some(hub.watch_membership(node.clone(), own_hub_member));
    }
    let _metrics_listener = metrics_listener.map(|listener| {
        tracing::info!(
            addr = %listener.addr(),
            auth_required = listener.auth_required(),
            "serving Prometheus metrics on the dedicated listener"
        );
        listener.spawn(scrape_state, runtime.shutdown_tx.subscribe())
    });
    let mut database_timing = None;
    let soak_passed = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let serving = async {
        let http_bind_started = Instant::now();
        wait_for_embedded_http_bind(http_addr, &bind_probe_path, &bind_probe_token).await?;
        tracing::info!(
            stage = "http_bind_wait",
            elapsed_ms = u64::try_from(http_bind_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "startup stage completed"
        );
        let schema_enrollment_started = Instant::now();
        // A backup that owes requests from before a switch cannot read what
        // they change, so its schema is checked once it is active again,
        // before it runs the agent.
        let mut schema_waits = false;
        if let Err(error) = gents_store::schema::catalog::ensure_runtime_owned(node.clone()).await {
            if !gents_store::local::postponed_device_group::owes(&node).await {
                return Err(gents_store::local::storage_backend::classify_store_error(
                    error, &data_dir,
                )
                .into());
            }
            tracing::info!("this backup owes requests; its runtime schema check waits for them");
            schema_waits = true;
        }
        if !matches!(effective_tool_ceiling, ToolCeilingArg::MetaOnly) {
            // A root that does not resolve builds no host tools and is
            // reported by the runtime contract; only a resolvable root must
            // be covered by a published WorkspaceRoot before serving.
            if let Some(Ok(root)) = effective_tool_root
                .as_deref()
                .map(gents_session::workspace::root_resolution::resolve_configured_tool_root)
            {
                gents_session::surface_root::root_admission::ensure_configured_root_published(&node, &root)
                    .await
                    .context("checking the configured host tool root against published WorkspaceRoot documents")?;
            }
        }
        #[cfg(feature = "vera")]
        let backup_desk =
            gents_store::node_extension::attached::<gents_shared_home::HomeDesk>(&node);
        #[cfg(feature = "vera")]
        let mut started_as_backup = match &backup_desk {
            Some(desk) => {
                !desk
                    .standing()
                    .await
                    .context("checking shared home device standing at startup")?
                    .active
            }
            None => false,
        };
        #[cfg(not(feature = "vera"))]
        let started_as_backup = false;
        let mut prior_run_observation = None;
        if !started_as_backup {
            let claimed =
                gents::runtime::startup_readiness::claim_startup_readiness(&node, identity.did())
                    .await
                    .context("claiming the readiness this home's previous process left behind");
            match claimed {
                Ok(observation) => {
                    prior_run_observation = Some(observation);
                }
                #[cfg(feature = "vera")]
                Err(_) if demoted_during_startup(backup_desk.as_deref()).await => {
                    started_as_backup = true;
                }
                Err(error) => return Err(error),
            }
        }
        wait_for_p2p_transport_bind(node.as_ref(), p2p_transport).await;
        client_access_ready.store(true, std::sync::atomic::Ordering::Release);
        #[cfg(feature = "test-fixtures")]
        stall_after_client_access(args.stall_after_client_access.as_deref()).await?;
        gents_store::local::store_key::upgrade::finish(&data_dir)?;
        let schema = gents_p2p::p2p_reconcile::read_client_replicated_schema(node.clone())
            .await
            .context("reading client route collection versions after migrations")?;
        replicated_schema.set(schema).ok();
        let ensured = gents_p2p::p2p_reconcile::ensure_enrollment_network(
            &node,
            identity.as_ref(),
            &node_name,
        )
        .await;
        let enrollment_network = match ensured {
            Ok(network) => network,
            #[cfg(feature = "vera")]
            Err(_)
                if !started_as_backup && demoted_during_startup(backup_desk.as_deref()).await =>
            {
                started_as_backup = true;
                gents_p2p::p2p_reconcile::ensure_enrollment_network(
                    &node,
                    identity.as_ref(),
                    &node_name,
                )
                .await
                .context("ensuring authenticated enrollment network")?
            }
            Err(error) => return Err(error).context("ensuring authenticated enrollment network"),
        };
        owner_staged.serve(&node, identity.clone());
        *enrollment_decisions.write().await = Some(
            crate::http::enrollment::EnrollmentDecisionService::new(identity.clone(), node.clone()),
        );
        tracing::info!(
            stage = "schema_and_enrollment",
            elapsed_ms =
                u64::try_from(schema_enrollment_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            "startup stage completed"
        );
        let signal_tx = runtime.shutdown_tx.clone();
        nuclei::spawn(async move {
            wait_for_shutdown_signal().await;
            let _ = signal_tx.send(true);
        })
        .detach();

        #[cfg(feature = "vera")]
        if let Some(desk) = backup_desk.as_ref() {
            let mut standby = BackupStandby {
                node: &node,
                desk,
                home_dir: &home_dir,
                graphql_url: &graphql_url,
                node_name: &node_name,
                node_did: identity.did(),
                p2p_transport,
                p2p_hub_count: gents_p2p::p2p::hubs::configured_hub_count(&node),
                p2p_admission: p2p_admission.clone(),
                p2p_admission_state: p2p_admission_state.clone(),
                effective_tool_ceiling,
                effective_tool_root: effective_tool_root.as_deref(),
                serve_lifecycle: &serve_lifecycle,
                native_reservation: &mut native_reservation,
                startup: &mut startup,
                client: client.as_ref(),
                shutdown_rx: runtime.shutdown_tx.subscribe(),
                reported: false,
            };
            if !hold_until_agent(&mut standby, started_as_backup, &mut prior_run_observation)
                .await?
            {
                return Ok(());
            }
        }
        if schema_waits {
            if let Err(error) =
                gents_store::schema::catalog::ensure_runtime_owned(node.clone()).await
            {
                return Err(gents_store::local::storage_backend::classify_store_error(
                    error, &data_dir,
                )
                .into());
            }
        }

        let oauth_broker = args
            .oauth_broker_file
            .as_deref()
            .map(gents_inference::auth::credential::OAuthBrokerClient::from_file)
            .transpose()
            .context("loading --oauth-broker-file")?;

        let (ready_tx, mut ready_rx) = watch::channel(ProcessLifecycleState::Uninitialized);
        let (configuration_tx, mut configuration_rx) =
            watch::channel::<Option<RuntimeConfigurationObservation>>(None);

        let runtime_ready_started = Instant::now();
        let agent = Gents::from_default_agent_documents(
            node.clone(),
            identity.clone(),
            DocumentRuntimeOptions {
                backend_admission: Some(backend_admission),
                mcp_pool: Some(McpPool::with_edge(executor.clone())),
                local_hostname: Some(local_hostname),
                tool_ceiling,
                plugin_home: Some(home_dir.clone()),
                native_executables: gents_tools::native::NativeExecutables {
                    host: client.host_executable(),
                    fs_runner: args.fs_runner.clone(),
                    ux_preview_assets: args.ux_preview_assets.clone(),
                },
                backend_health: Some(backend_health.clone()),
                oauth_broker,
                p2p_intervals: p2p_intervals(&args),
                system_log: args.system_log,
                registry_url: Some(gents_pack::pack::registry::resolve_registry_url_for_home(
                    args.registry.as_deref(),
                    Some(&home_dir),
                )),
                process_state_observer: Some(Arc::new(CliReadyObserver { tx: ready_tx })),
                runtime_snapshot_observer: Some(Arc::new(CliRuntimeSnapshotObserver {
                    configuration_tx,
                    activation_tx,
                })),
                prior_run_observation,
                recovery_mode: in_recovery_mode,
                ..Default::default()
            },
        )
        .await
        .with_context(|| {
            format!(
                "starting gents server from {}\n{}",
                home_dir.display(),
                client.start_failure_hint(&home_dir)
            )
        })?;
        let agent = agent
            .with_background_process_records(data_dir.join("background-processes"))
            .with_task_hook_records(data_dir.join("task-hooks"));
        let runtime_configuration_probe = agent.clone();
        activation_runtime
            .set(agent.clone())
            .map_err(|_| anyhow::anyhow!("runtime activation probe was initialized twice"))?;

        let runtime_access = store_access.clone();
        #[cfg(feature = "vera")]
        let demotion_desk = backup_desk.clone();
        runtime.start(move |shutdown_rx| async move {
            let _runtime_access = runtime_access;
            #[cfg(feature = "vera")]
            {
                let (agent_shutdown_tx, agent_shutdown_rx) = watch::channel(*shutdown_rx.borrow());
                let mut outer_shutdown = shutdown_rx;
                let mut active_rx = demotion_desk.as_ref().map(|desk| desk.subscribe_active());
                let guard = nuclei::spawn(async move {
                    if let Some(ref mut active_rx) = active_rx {
                        nuclei::select! {
                            biased;
                            _ = outer_shutdown.wait_for(|stopping| *stopping) => {}
                            changed = active_rx.wait_for(|active| !*active) => {
                                if changed.is_ok() {
                                    tracing::info!(
                                        "shared home device demoted to backup; stopping active agent loop"
                                    );
                                }
                            }
                        }
                    } else {
                        let _ = outer_shutdown.wait_for(|stopping| *stopping).await;
                    }
                    let _ = agent_shutdown_tx.send(true);
                });
                let result = agent.run(agent_shutdown_rx).await;
                guard.abort();
                result
            }
            #[cfg(not(feature = "vera"))]
            agent.run(shutdown_rx).await
        });
        let outcome: Result<()> = async {
            if in_recovery_mode {
                loop {
                    if matches!(
                        *ready_rx.borrow(),
                        ProcessLifecycleState::Recovering | ProcessLifecycleState::Ready
                    ) {
                        break;
                    }

                    nuclei::select! {
                        changed = ready_rx.changed() => {
                            if changed.is_err() {
                                return runtime_exit_before_readiness(runtime.join().await);
                            }
                        }
                        result = runtime.join() => return result,
                    }
                }

                if let (Some(bundle_path), Some(report)) = (
                    recovery_bundle_path.clone(),
                    activation_runtime
                        .get()
                        .and_then(|runtime| runtime.last_startup_recovery()),
                ) {
                    match nuclei::task::spawn_blocking(move || {
                        let file_name = bundle_path
                            .file_name()
                            .and_then(|name| name.to_str())
                            .unwrap_or_default()
                            .to_owned();
                        let updated =
                            gents_service::boot_sentinel::update_recovery_bundle_startup_report(
                                &bundle_path,
                                report,
                            )?;
                        Ok::<_, gents_service::boot_sentinel::BootSentinelError>(
                            updated.metadata(file_name),
                        )
                    })
                    .await
                    {
                        Ok(updated_meta) => {
                            recovery_status_state.update_recovery_latest_bundle(Some(updated_meta));
                        }
                        Err(error) => {
                            tracing::warn!(
                                %error,
                                "could not attach startup recovery report to recovery evidence bundle"
                            );
                        }
                    }
                }

                let p2p_status =
                    load_local_server_p2p_status(node.as_ref(), p2p_transport, p2p_admission)
                        .await?;
                write_runtime_state(
                    &home_dir,
                    &StoredRuntimeState {
                        home: home_dir.to_string_lossy().to_string(),
                        graphql: graphql_url.clone(),
                        node_name: node_name.clone(),
                        node_did: identity.did().to_string(),
                        default_agent_did: String::new(),
                        p2p_transport: p2p_status
                            .get("p2p_transport")
                            .and_then(Value::as_str)
                            .unwrap_or(P2pTransportArg::None.as_str())
                            .to_string(),
                        p2p_peer_id: p2p_status
                            .get("p2p_peer_id")
                            .and_then(Value::as_str)
                            .map(ToOwned::to_owned),
                        p2p_listen_addresses: p2p_status
                            .get("p2p_listen_addresses")
                            .and_then(Value::as_array)
                            .map(|rows| {
                                rows.iter()
                                    .filter_map(Value::as_str)
                                    .map(ToOwned::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default(),
                        p2p_admission: p2p_admission_state,
                        p2p_hub_count: gents_p2p::p2p::hubs::configured_hub_count(
                            &node,
                        ),
                    },
                )?;
                if let Some((expected, updated)) = startup
                    .as_ref()
                    .and_then(|startup| startup.pending_config.as_ref())
                {
                    crate::prepare_runtime::commit_root_change(&home_dir, expected, updated)?;
                }
                serve_lifecycle.mark_ready();
                if args.report_database_time {
                    let timing = gents_store::database_timing::DatabaseTiming::for_node(&node);
                    let before = timing.elapsed();
                    database_timing = Some((timing, before));
                }

                let output = json!({
                    "status": "serving",
                    "node_readiness": Value::Null,
                    "readiness_status": "recovery",
                    "home": home_dir,
                    "node_name": node_name,
                    "node_did": identity.did(),
                    "default_agent_did": "",
                    "tool_ceiling": format_tool_ceiling(effective_tool_ceiling),
                    "tool_root": effective_tool_root,
                    "runnable_agents": json!([]),
                    "unavailable_agents": json!([]),
                    "graphql": graphql_url,
                    "p2p_transport": p2p_status
                        .get("p2p_transport")
                        .cloned()
                        .unwrap_or(Value::String(P2pTransportArg::None.as_str().to_string())),
                    "p2p_peer_id": p2p_status.get("p2p_peer_id").cloned().unwrap_or(Value::Null),
                    "p2p_listen_addresses": p2p_status
                        .get("p2p_listen_addresses")
                        .cloned()
                        .unwrap_or_else(|| json!([])),
                    "p2p_admission": p2p_status.get("p2p_admission").cloned().unwrap_or(Value::Null),
                    "apply_root": Value::Null,
                    "recovery": recovery_status_state.recovery_status(),
                });
                if !started_as_backup {
                    drop(native_reservation.take());
                    if let Some(crate::prepare_runtime::PreparedStartup {
                        reservation,
                        outcome,
                        ..
                    }) = startup.take()
                    {
                        let report =
                            gents_protocol::serve_lifecycle::preparation::RuntimePreparationResult::Ready {
                                outcome,
                                home: home_dir.to_string_lossy().into_owned(),
                                node_did: identity.did().to_owned(),
                                graphql: graphql_url.clone(),
                                build: gents_store::service::executable_build_id().await?,
                            };
                        if let Err(error) = crate::prepare_runtime::emit(report).await {
                            tracing::warn!(%error, "runtime preparation channel closed after recovery readiness; native work remains owned");
                        }
                        drop(reservation);
                    } else {
                        client.report(&output)?;
                    }
                }
                tracing::warn!(
                    posture = ?boot_posture,
                    fenced_subsystems = ?recovery_fenced_subsystems,
                    "gents server is running in fenced Recovery Mode; inspect with `gents runtime recovery status` or `gents runtime recovery inspect`, then run `gents runtime recovery promote` and restart when ready"
                );
                return runtime.join().await;
            }

            loop {
                if *ready_rx.borrow() == ProcessLifecycleState::Ready {
                    break;
                }

                nuclei::select! {
                    changed = ready_rx.changed() => {
                        if changed.is_err() {
                            break;
                        }
                    }
                    result = runtime.join() => return result,
                }
            }

            let p2p_status = load_local_server_p2p_status(
                node.as_ref(),
                p2p_transport,
                p2p_admission,
            )
            .await?;
            let enrollment_network = match enrollment_network {
                Some(network) => Some(network),
                None => enrollment_network_once_active(&node, identity.as_ref(), &node_name).await?,
            };
            if let (Some(p2p), Some(network)) =
                (gents_store::node_access::operations(&node), enrollment_network)
            {
                *enrollment_offer_issuer.write().await =
                    Some(gents_p2p::p2p_reconcile::EnrollmentOfferIssuer::new(
                        node.clone(),
                        identity.clone(),
                        p2p,
                        network.network_id,
                        identity.did().to_string(),
                        "client".to_string(),
                    ));
            }

            let configuration_before_apply =
                match wait_for_runtime_configuration(&mut configuration_rx, None).await {
                    Ok(observation) => observation,
                    Err(error) => return Err(error),
                };

            let applied_pack = match args.apply_root.as_ref() {
                Some(root) => {
                    match apply_pack_after_ready(node.clone(), &graphql_url, &home_dir, root, args.apply_prune, &args.apply_inference_slots, client.as_ref()).await {
                        Ok(outcome) => Some(outcome),
                        Err(error) => {
                            return Err(error).with_context(|| {
                                format!(
                                    "server --apply-root {} failed; the runtime was shut down rather \
                                     than serving without the requested pack. Schema registration is \
                                     not transactional, so schemas/ may be partially applied — fix \
                                     the pack and restart.",
                                    root.display()
                                )
                            });
                        }
                    }
                }
                None => None,
            };

            let readiness_fence = applied_pack
                .as_ref()
                .map(|outcome| PostApplyReadinessFence {
                    expected_default_agent_did: outcome.expected_default_agent_did.clone(),
                    expected_agent_dids: outcome.expected_agent_dids.clone(),
                });

            if applied_pack.is_some() {
                let probe_options =
                    gents_inference::backends::health::BackendProberOptions::default();
                let probe_client = gents_protocol::graphql::http_client_builder()
                    .and_then(net::http::ClientBuilder::build)
                    .context("building post-apply backend probe client")?;
                let probe_outcome = gents_inference::backends::health::run_backend_probe_cycle(
                    node.clone(),
                    &probe_client,
                    &backend_health,
                    &probe_options,
                    identity.did(),
                )
                .await;
                tracing::debug!(
                    promoted_backends = probe_outcome.promotable.len(),
                    routing_flips = probe_outcome.flipped.len(),
                    "completed post-apply backend readiness probe"
                );

                let expected_fingerprint = match runtime_configuration_probe
                    .document_runtime_configuration_fingerprint()
                    .await
                {
                    Ok(fingerprint) => fingerprint,
                    Err(error) => {
                        return Err(error).context("resolving applied runtime configuration");
                    }
                };
                if expected_fingerprint != configuration_before_apply.fingerprint {
                    let published = match wait_for_runtime_configuration(
                        &mut configuration_rx,
                        Some(expected_fingerprint.as_str()),
                    )
                    .await
                    {
                        Ok(observation) => observation,
                        Err(error) => return Err(error),
                    };
                    if published.generation <= configuration_before_apply.generation {
                        anyhow::bail!(
                            "runtime published changed configuration without advancing generation: {} -> {}",
                            configuration_before_apply.generation,
                            published.generation,
                        );
                    }
                }
            }

            let readiness = match await_startup_readiness(
                &mut runtime,
                &mut ready_rx,
                wait_for_live_node_readiness(
                    &runtime_graphql,
                    identity.did(),
                    readiness_fence.as_ref(),
                ),
            )
            .await
            {
                Ok(readiness) => readiness,
                Err(error) => return Err(error),
            };
            tracing::info!(
                stage = "runtime_ready",
                elapsed_ms =
                    u64::try_from(runtime_ready_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                total_elapsed_ms =
                    u64::try_from(serve_startup_started.elapsed().as_millis()).unwrap_or(u64::MAX),
                "startup stage completed"
            );
            let default_agent_did = readiness.snapshot.default_agent_did.clone();
            let runnable_agents = readiness
                .snapshot
                .agents
                .iter()
                .filter(|entry| entry.state == AgentReadinessState::Ready)
                .map(|entry| json!({ "agent_did": entry.agent_did }))
                .collect::<Vec<_>>();
            let unavailable_agents = readiness
                .snapshot
                .agents
                .iter()
                .filter_map(|entry| {
                    entry.reason.map(|reason| {
                        json!({
                            "agent_did": entry.agent_did,
                            "reason": reason,
                            "message": reason.public_message(),
                        })
                    })
                })
                .collect::<Vec<_>>();
            let readiness_status = if readiness.is_ready() {
                "ready"
            } else {
                "degraded"
            };
            let node_readiness = serde_json::to_value(&readiness.snapshot)
                .context("serializing durable node readiness")?;
            let pack_apply = applied_pack.map(|outcome| outcome.report);

            write_runtime_state(
                &home_dir,
                &StoredRuntimeState {
                    home: home_dir.to_string_lossy().to_string(),
                    graphql: graphql_url.clone(),
                    node_name: node_name.clone(),
                    node_did: identity.did().to_string(),
                    default_agent_did: default_agent_did.clone(),
                    p2p_transport: p2p_status
                        .get("p2p_transport")
                        .and_then(Value::as_str)
                        .unwrap_or(P2pTransportArg::None.as_str())
                        .to_string(),
                    p2p_peer_id: p2p_status
                        .get("p2p_peer_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                    p2p_listen_addresses: p2p_status
                        .get("p2p_listen_addresses")
                        .and_then(Value::as_array)
                        .map(|rows| {
                            rows.iter()
                                .filter_map(Value::as_str)
                                .map(ToOwned::to_owned)
                                .collect()
                        })
                        .unwrap_or_default(),
                    p2p_admission: p2p_admission_state,
                    p2p_hub_count: gents_p2p::p2p::hubs::configured_hub_count(&node),
                },
            )?;
            if let Some((expected, updated)) = startup.as_ref().and_then(|startup| startup.pending_config.as_ref()) {
                crate::prepare_runtime::commit_root_change(&home_dir, expected, updated)?;
            }
            let event_sources_error = match await_startup_readiness(
                &mut runtime,
                &mut ready_rx,
                async {
                    let obs = event_sources_rx
                        .wait_for(|observation| observation.event.is_some())
                        .await
                        .map_err(|_| anyhow::anyhow!("event source observer channel closed"))?;
                    Ok(obs
                        .event
                        .as_ref()
                        .and_then(|(_, _, outcome)| outcome.as_ref().err().cloned()))
                },
            )
            .await
            {
                Ok(error) => error,
                Err(error) => return Err(error),
            };
            serve_lifecycle.mark_ready();
            soak_passed.store(true, std::sync::atomic::Ordering::Release);
            if args.report_database_time {
                let timing = gents_store::database_timing::DatabaseTiming::for_node(&node);
                let before = timing.elapsed();
                database_timing = Some((timing, before));
            }

            let output = json!({
                "status": "serving",
                "event_sources_reconciled": event_sources_error.is_none(),
                "event_sources_error": event_sources_error,
                "node_readiness": node_readiness,
                "readiness_status": readiness_status,
                "home": home_dir,
                "node_name": node_name,
                "node_did": identity.did(),
                "default_agent_did": default_agent_did,
                "tool_ceiling": format_tool_ceiling(effective_tool_ceiling),
                "tool_root": effective_tool_root,
                "runnable_agents": runnable_agents,
                "unavailable_agents": unavailable_agents,
                "graphql": graphql_url,
                "p2p_transport": p2p_status.get("p2p_transport").cloned().unwrap_or(Value::String(default_p2p_transport())),
                "p2p_peer_id": p2p_status.get("p2p_peer_id").cloned().unwrap_or(Value::Null),
                "p2p_listen_addresses": p2p_status.get("p2p_listen_addresses").cloned().unwrap_or_else(|| json!([])),
                "p2p_admission": p2p_status.get("p2p_admission").cloned().unwrap_or(Value::Null),
                "apply_root": pack_apply,
            });
            if !started_as_backup {
                drop(native_reservation.take());
                if let Some(crate::prepare_runtime::PreparedStartup { reservation, outcome, .. }) = startup.take() {
                    let report = gents_protocol::serve_lifecycle::preparation::RuntimePreparationResult::Ready {
                        outcome,
                        home: home_dir.to_string_lossy().into_owned(),
                        node_did: identity.did().to_owned(),
                        graphql: graphql_url.clone(),
                        build: gents_store::service::executable_build_id().await?,
                    };
                    if let Err(error) = crate::prepare_runtime::emit(report).await {
                        tracing::warn!(%error, "runtime preparation channel closed after readiness; native work remains owned");
                    }
                    drop(reservation);
                } else {
                    client.report(&output)?;
                }
            }
            if p2p_transport == P2pTransportArg::Pinc {
                if let Some(admission) = output.get("p2p_admission") {
                    tracing::info!(
                        "P2P admission: pending_dags={} push_tasks={} dag_fetches={} rate_burst={} rate/s={}",
                        admission
                            .get("max_pending_dags")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        admission
                            .get("max_concurrent_push_tasks")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        admission
                            .get("max_concurrent_dag_fetches")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        admission
                            .get("rate_limit_burst")
                            .and_then(serde_json::Value::as_u64)
                            .unwrap_or(0),
                        admission
                            .get("rate_limit_rate")
                            .and_then(serde_json::Value::as_f64)
                            .unwrap_or(0.0),
                    );
                }
                tracing::info!(
                    "gents server is running with PINC P2P. Press Ctrl-C to stop. Open the desktop app to use this node, or run `gents` in another terminal."
                );
            } else {
                tracing::info!("gents server is running local-only. Press Ctrl-C to stop.");
            }

            runtime.join().await
        }
        .await;
        outcome
    };
    let serve_result: Result<()> = nuclei::select! {
        result = serving => result,
        shut_out = postponed_device_group_refusal(&node) => Err(shut_out)
            .context("checking this device's membership of its account's device group once it owed no requests"),
        // Exits inside this arm's future: a handler would run only after
        // `serving` and everything it holds had been dropped.
        _ = async {
            home_watch::home_gone(&home_dir, home_identity).await;
            home_watch::exit_home_gone(stderr, &home_dir)
        } => unreachable!("the home watch exits the process"),
    };

    // Every serving path, including a runtime that stopped on its own, reaches
    // the flush below; a replaced home must not receive it.
    if home_watch::home_replaced(&home_dir, home_identity).await {
        home_watch::exit_home_gone(stderr, &home_dir);
    }
    // Declared before the drain, so a process that opens this home while it
    // runs (a supervisor's or a desktop's next start) waits for the release
    // instead of being refused (Lean `StoreHandoff.decide`). The release
    // itself is this process ending its claim.
    drop(
        store_lifetime
            .as_ref()
            .and_then(gents_store::config_client::ConfigAccess::begin_store_release),
    );
    if let Some((timing, before)) = database_timing {
        let report = gents_store::database_timing::DatabaseTimingReport::DatabaseTiming {
            database_ms: (timing.elapsed() - before).as_millis() as u64,
        };
        if let Err(error) = client.report(&json!(report)) {
            tracing::warn!(%error, "failed to report database time");
        }
    }
    let runtime_result = gents::runtime::shutdown::observe_stage(
        "agent_drain",
        gents::runtime::shutdown::agent_drain_budget(),
        runtime.finish(serve_result),
    )
    .await;

    gents::runtime::shutdown::observe_stage(
        "node_close",
        gents::runtime::shutdown::node_close_budget(),
        runtime.shutdown_node(runtime_result.is_ok()),
    )
    .await;
    if runtime_result.is_ok() {
        if let Some(boot_id) = boot_id {
            let sentinel_home = home_dir.clone();
            let soak_ok = soak_passed.load(std::sync::atomic::Ordering::Acquire);
            if let Err(error) = nuclei::task::spawn_blocking(move || {
                gents_service::boot_sentinel::record_clean_shutdown_with_soak(
                    &sentinel_home,
                    &boot_id,
                    soak_ok,
                )
            })
            .await
            {
                tracing::warn!(%error, "could not mark runtime boot sentinel as clean exit");
            }
        }
    }
    runtime_result
}

type HubWatch = (nuclei::sync::oneshot::Sender<()>, edge::Task<()>);

struct ServeRuntime {
    executor: edge::Edge,
    shutdown_tx: watch::Sender<bool>,
    shutdown_rx: Option<watch::Receiver<bool>>,
    handle: Option<edge::Task<Result<()>>>,
    device_watch: Option<edge::Task<()>>,
    hub_watch: Option<HubWatch>,
    eval_supervisor: Option<Arc<crate::eval_supervisor::EvalRunSupervisor>>,
    shutdown_owner: Option<(
        Arc<gents::defra_node::Node>,
        gents_store::config_client::ConfigAccess,
    )>,
}

impl ServeRuntime {
    fn new(executor: edge::Edge) -> Self {
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        Self {
            executor,
            shutdown_tx,
            shutdown_rx: Some(shutdown_rx),
            handle: None,
            device_watch: None,
            hub_watch: None,
            eval_supervisor: None,
            shutdown_owner: None,
        }
    }

    fn with_eval_supervisor(
        mut self,
        supervisor: Arc<crate::eval_supervisor::EvalRunSupervisor>,
    ) -> Self {
        self.eval_supervisor = Some(supervisor);
        self
    }

    fn start<F, Fut>(&mut self, run: F)
    where
        F: FnOnce(watch::Receiver<bool>) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<()>> + Send + 'static,
    {
        let shutdown_rx = self
            .shutdown_rx
            .take()
            .expect("ServeRuntime can only start once");
        self.handle = Some(
            self.executor
                .spawn(run(shutdown_rx))
                .within(std::time::Duration::MAX),
        );
    }

    fn retain_shutdown_owner(
        mut self,
        node: Arc<gents::defra_node::Node>,
        access: gents_store::config_client::ConfigAccess,
    ) -> Self {
        #[cfg(feature = "vera")]
        {
            self.device_watch = gents_shared_home::watch_device_switches(
                &self.executor,
                &node,
                self.shutdown_tx.subscribe(),
            );
        }
        self.shutdown_owner = Some((node, access));
        self
    }

    async fn shutdown_node(&mut self, graceful: bool) {
        if let Some((node, access)) = self.shutdown_owner.take() {
            let hub_watch = self.hub_watch.take();
            shutdown_claimed_node(&self.executor, node, access, hub_watch, graceful).await;
        }
    }

    async fn join(&mut self) -> Result<()> {
        let Some(handle) = self.handle.as_mut() else {
            return Ok(());
        };
        let joined = handle.await;
        self.handle = None;
        match joined {
            Ok(result) => result,
            Err(error) => Err(anyhow::anyhow!(
                "gents runtime task failed to join: {error}"
            )),
        }
    }

    async fn finish(&mut self, outcome: Result<()>) -> Result<()> {
        if let Some(supervisor) = self.eval_supervisor.take() {
            supervisor.shutdown().await;
        }
        self.shutdown_tx.send_replace(true);
        let drained = self.join().await;
        join_device_watch(self.device_watch.take()).await;
        match (outcome, drained) {
            (Ok(()), drained) => drained,
            (Err(error), Ok(())) => Err(error),
            (Err(error), Err(drain_error)) => {
                Err(error.context(format!("runtime shutdown also failed: {drain_error:#}")))
            }
        }
    }
}

impl Drop for ServeRuntime {
    fn drop(&mut self) {
        let eval_supervisor = self.eval_supervisor.take();
        if let Some(supervisor) = &eval_supervisor {
            supervisor.cancel_all();
        }
        self.shutdown_tx.send_replace(true);
        let handle = self.handle.take();
        let device_watch = self.device_watch.take();
        let hub_watch = self.hub_watch.take();
        if let Some((node, access)) = self.shutdown_owner.take() {
            let executor = self.executor.clone();
            let _cleanup = self.executor.spawn(async move {
                if let Some(supervisor) = eval_supervisor {
                    supervisor.shutdown().await;
                }
                if let Some(handle) = handle {
                    match handle.within(std::time::Duration::MAX).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(
                                error = %error,
                                "gents runtime task failed during cancelled serve shutdown"
                            );
                        }
                        Err(error) => {
                            tracing::warn!(
                                error = %error,
                                "gents runtime task failed to join during cancelled serve shutdown"
                            );
                        }
                    }
                }
                join_device_watch(device_watch).await;
                shutdown_claimed_node(&executor, node, access, hub_watch, false).await;
            });
        }
    }
}

async fn join_device_watch(watch: Option<edge::Task<()>>) {
    if let Some(watch) = watch {
        if let Err(error) = watch.within(std::time::Duration::MAX).await {
            tracing::warn!(%error, "the shared home watcher failed to join");
        }
    }
}

async fn shutdown_claimed_node(
    executor: &edge::Edge,
    node: Arc<gents::defra_node::Node>,
    access: gents_store::config_client::ConfigAccess,
    hub_watch: Option<HubWatch>,
    #[cfg_attr(not(feature = "vera"), allow(unused_variables))] graceful: bool,
) {
    let shutdown = executor.spawn(async move {
        #[cfg(feature = "vera")]
        if graceful {
            const SHUTDOWN_HANDOVER_BUDGET: std::time::Duration = std::time::Duration::from_secs(5);
            if let Err(error) = gents_shared_home::hand_over_on_leave_bounded(
                &node,
                SHUTDOWN_HANDOVER_BUDGET,
            )
            .await
            {
                tracing::warn!(%error, "could not hand the shared home over before shutdown");
            }
        }
        if let Some((stop, watch)) = hub_watch {
            let _ = stop.send(());
            join_device_watch(Some(watch)).await;
        }
        if let Err(error) = node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down embedded node");
        }
        drop(node);
        drop(access);
    });
    if let Err(error) = shutdown.within(std::time::Duration::MAX).await {
        tracing::warn!(%error, "embedded node shutdown task failed to join");
    }
}

struct ServerIdentity {
    identity: Arc<dyn NodeIdentity>,
    node_identity_did: Option<String>,
}

fn resolve_server_identity(
    args: &ServeArgs,
    init_config: Option<&StoredInitConfig>,
    home_dir: &Path,
    node_name: &str,
) -> Result<ServerIdentity> {
    if let Some(config) = init_config {
        let node_did = config.node_did.trim();
        if has_node_did(node_did)
            && args.key_path.is_none()
            && config
                .key_path
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            return resolve_no_key_server_identity(config, home_dir);
        }
    }

    let key_path = resolve_server_key_path(args, init_config, home_dir, node_name)?;
    ensure_key_path_exists_for_initialized_did(init_config, &key_path)?;
    let identity = if init_config.is_some_and(|config| has_node_did(&config.node_did)) {
        KeyIdentity::load_existing(&key_path, None).context("loading node identity key")?
    } else {
        KeyIdentity::load_or_create(&key_path, None)
            .context("creating or loading node identity key")?
    };
    let identity = Arc::new(identity);
    ensure_identity_matches_init_config(init_config, identity.did())?;
    let node_identity_did = identity.did().to_string();
    Ok(ServerIdentity {
        identity,
        node_identity_did: Some(node_identity_did),
    })
}

fn resolve_no_key_server_identity(
    config: &StoredInitConfig,
    home_dir: &Path,
) -> Result<ServerIdentity> {
    let identity = gents_service::home_state::load_initialized_home_identity(home_dir, config)?;
    Ok(ServerIdentity {
        node_identity_did: Some(identity.did().to_string()),
        identity,
    })
}

fn default_p2p_transport() -> String {
    P2pTransportArg::Pinc.as_str().to_string()
}

fn resolve_server_key_path(
    args: &ServeArgs,
    init_config: Option<&StoredInitConfig>,
    home_dir: &Path,
    node_name: &str,
) -> Result<PathBuf> {
    if let Some(path) = args.key_path.clone() {
        return Ok(path);
    }

    if let Some(config) = init_config {
        if let Some(path) = config
            .key_path
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            return Ok(PathBuf::from(path));
        }
    }

    Ok(default_key_path(home_dir, node_name))
}

fn ensure_identity_matches_init_config(
    init_config: Option<&StoredInitConfig>,
    resolved_did: &str,
) -> Result<()> {
    let Some(config) = init_config else {
        return Ok(());
    };
    if has_node_did(&config.node_did) && config.node_did.trim() != resolved_did {
        anyhow::bail!(
            "initialized home node DID {} does not match loaded identity DID {}; repair init.json or use the correct --key-path",
            config.node_did,
            resolved_did
        );
    }
    Ok(())
}

fn ensure_key_path_exists_for_initialized_did(
    init_config: Option<&StoredInitConfig>,
    key_path: &Path,
) -> Result<()> {
    let Some(config) = init_config else {
        return Ok(());
    };
    if has_node_did(&config.node_did) && !key_path.exists() {
        anyhow::bail!(
            "initialized home node DID {} requires identity key {} to already exist; restore the configured key, pass --key-path for the matching key, or bootstrap the host identity backend first",
            config.node_did,
            key_path.display()
        );
    }
    Ok(())
}

fn has_node_did(did: &str) -> bool {
    !did.trim().is_empty()
}

fn default_p2p_secret_key_path(home_dir: &Path) -> PathBuf {
    home_dir.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME)
}

#[cfg(feature = "vera")]
struct BackupStandby<'a> {
    node: &'a Arc<gents::defra_node::Node>,
    desk: &'a Arc<gents_shared_home::HomeDesk>,
    home_dir: &'a Path,
    graphql_url: &'a str,
    node_name: &'a str,
    node_did: &'a str,
    p2p_transport: P2pTransportArg,
    p2p_hub_count: usize,
    p2p_admission: Option<Value>,
    p2p_admission_state: Option<P2pAdmissionState>,
    effective_tool_ceiling: ToolCeilingArg,
    effective_tool_root: Option<&'a Path>,
    serve_lifecycle: &'a ServeLifecycleHandle,
    native_reservation: &'a mut Option<gents_store::local::home::RuntimeStartupReservation>,
    startup: &'a mut Option<crate::prepare_runtime::PreparedStartup>,
    client: &'a dyn ServeClient,
    shutdown_rx: watch::Receiver<bool>,
    /// Whether this process reported its readiness already: it reports once.
    reported: bool,
}

/// The refusal of a device group check that was postponed at startup because
/// this device, a backup, still owed requests from before a switch: until the
/// check passes the node keeps everything the group gates closed, and a
/// device the check refuses stops serving as it would have at startup.
/// Pending forever when no check was postponed or the check passes.
async fn postponed_device_group_refusal(
    node: &Arc<gents::defra_node::Node>,
) -> gents_store::local::backend_protection::BackendProtectionError {
    use gents_store::local::postponed_device_group::PostponedDeviceGroup;
    if let Some(postponed) = gents_store::node_extension::attached::<PostponedDeviceGroup>(node) {
        match postponed.settle(node).await {
            Ok(()) => tracing::info!("the postponed device group check passed"),
            Err(error) => return error,
        }
    }
    std::future::pending().await
}

/// The enrollment network of a device that had none when it started: a
/// backup that owed requests then publishes nothing, and by now the device
/// runs the agent, so it is active and a postponed device group check no
/// longer waits. `None` on a home that serves without one.
async fn enrollment_network_once_active(
    node: &Arc<gents::defra_node::Node>,
    identity: &dyn gents_store::identity::NodeIdentity,
    node_name: &str,
) -> Result<Option<gents_protocol::network_token::NetworkRecord>> {
    use gents_store::local::postponed_device_group::PostponedDeviceGroup;
    if let Some(postponed) = gents_store::node_extension::attached::<PostponedDeviceGroup>(node) {
        postponed.settle(node).await.context(
            "checking this device's membership of its account's device group once it owed no requests",
        )?;
    }
    gents_p2p::p2p_reconcile::ensure_enrollment_network(node, identity, node_name)
        .await
        .context("ensuring authenticated enrollment network")
}

/// Whether this device of a shared home started active and was demoted while
/// it started: its node learned that another device holds a later term and
/// stopped to follow it, so a startup write that failed meanwhile is not a
/// failure of the home, and the device goes on as a backup.
#[cfg(feature = "vera")]
async fn demoted_during_startup(desk: Option<&gents_shared_home::HomeDesk>) -> bool {
    let Some(desk) = desk else {
        return false;
    };
    match desk.settled_standing().await {
        Ok(standing) => !standing.active,
        Err(error) => {
            tracing::warn!(%error, "could not read this device's standing after a failed startup write");
            false
        }
    }
}

/// Until this device of a shared home runs the agent (`Ok(true)`) or shuts
/// down (`Ok(false)`): a backup waits in standby to be promoted, and a device
/// holding the home without the agent's documents, as a promoted backup
/// does, serves its node without an agent until it is a backup again. A
/// device that starts active in a term another device already superseded is
/// demoted once its node asks the other devices, and waits as a backup.
#[cfg(feature = "vera")]
async fn hold_until_agent(
    standby: &mut BackupStandby<'_>,
    mut backup: bool,
    prior_run_observation: &mut Option<gents_protocol::startup_recovery::PriorRunObservation>,
) -> Result<bool> {
    loop {
        if backup {
            if !serve_backup_until_active(standby).await? {
                return Ok(false);
            }
            let observation = gents::runtime::startup_readiness::claim_startup_readiness(
                standby.node,
                standby.node_did,
            )
            .await
            .context("claiming readiness after shared home promotion")?;
            *prior_run_observation = Some(observation);
        }
        if gents_documents::load_node(standby.node, standby.node_did)
            .await
            .context("checking the local Node document of the shared home's active device")?
            .is_some()
        {
            return Ok(true);
        }
        tracing::info!(
            node_did = %standby.node_did,
            "this device holds the shared home without its agent's documents; serving its node without an agent until shutdown or demotion"
        );
        let mut active_rx = standby.desk.subscribe_active();
        report_standby(standby, "holding").await?;
        nuclei::select! {
            biased;
            _ = standby.shutdown_rx.wait_for(|stopping| *stopping) => return Ok(false),
            changed = active_rx.wait_for(|active| !*active) => {
                if changed.is_err() {
                    return Ok(false);
                }
                tracing::info!("the device holding the shared home without an agent was demoted to backup");
            }
        }
        backup = true;
    }
}

/// Record this device's runtime state and, once per process, report it
/// serving as `readiness_status`, without the agent loop.
#[cfg(feature = "vera")]
async fn report_standby(standby: &mut BackupStandby<'_>, readiness_status: &str) -> Result<()> {
    let p2p_status = load_local_server_p2p_status(
        standby.node.as_ref(),
        standby.p2p_transport,
        standby.p2p_admission.clone(),
    )
    .await?;
    write_runtime_state(
        standby.home_dir,
        &StoredRuntimeState {
            home: standby.home_dir.to_string_lossy().to_string(),
            graphql: standby.graphql_url.to_owned(),
            node_name: standby.node_name.to_owned(),
            node_did: standby.node_did.to_owned(),
            default_agent_did: String::new(),
            p2p_transport: p2p_status
                .get("p2p_transport")
                .and_then(Value::as_str)
                .unwrap_or(P2pTransportArg::None.as_str())
                .to_string(),
            p2p_peer_id: p2p_status
                .get("p2p_peer_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
            p2p_listen_addresses: p2p_status
                .get("p2p_listen_addresses")
                .and_then(Value::as_array)
                .map(|rows| {
                    rows.iter()
                        .filter_map(Value::as_str)
                        .map(ToOwned::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            p2p_admission: standby.p2p_admission_state.clone(),
            p2p_hub_count: standby.p2p_hub_count,
        },
    )?;
    if let Some((expected, updated)) = standby
        .startup
        .as_ref()
        .and_then(|startup| startup.pending_config.as_ref())
    {
        crate::prepare_runtime::commit_root_change(standby.home_dir, expected, updated)?;
    }
    standby.serve_lifecycle.mark_ready();
    let output = json!({
        "status": "serving",
        "node_readiness": Value::Null,
        "readiness_status": readiness_status,
        "home": standby.home_dir,
        "node_name": standby.node_name,
        "node_did": standby.node_did,
        "default_agent_did": "",
        "tool_ceiling": format_tool_ceiling(standby.effective_tool_ceiling),
        "tool_root": standby.effective_tool_root,
        "runnable_agents": json!([]),
        "unavailable_agents": json!([]),
        "graphql": standby.graphql_url,
        "p2p_transport": p2p_status.get("p2p_transport").cloned().unwrap_or(Value::String(default_p2p_transport())),
        "p2p_peer_id": p2p_status.get("p2p_peer_id").cloned().unwrap_or(Value::Null),
        "p2p_listen_addresses": p2p_status.get("p2p_listen_addresses").cloned().unwrap_or_else(|| json!([])),
        "p2p_admission": p2p_status.get("p2p_admission").cloned().unwrap_or(Value::Null),
        "apply_root": Value::Null,
    });
    if std::mem::replace(&mut standby.reported, true) {
        return Ok(());
    }
    drop(standby.native_reservation.take());
    if let Some(crate::prepare_runtime::PreparedStartup {
        reservation,
        outcome,
        ..
    }) = standby.startup.take()
    {
        let report =
            gents_protocol::serve_lifecycle::preparation::RuntimePreparationResult::Ready {
                outcome,
                home: standby.home_dir.to_string_lossy().into_owned(),
                node_did: standby.node_did.to_owned(),
                graphql: standby.graphql_url.to_owned(),
                build: gents_store::service::executable_build_id().await?,
            };
        if let Err(error) = crate::prepare_runtime::emit(report).await {
            tracing::warn!(%error, "runtime preparation channel closed after backup standby readiness");
        }
        drop(reservation);
    } else {
        standby.client.report(&output)?;
    }
    Ok(())
}

/// Runs a paired Vera backup device in standby — serving HTTP (`/status`,
/// `/devices/recovery`), PINC `device_channel`, and switch watching without
/// writing ACP-protected readiness documents while Vera refuses backup
/// submissions — until shutdown (`Ok(false)`) or promotion to active
/// (`Ok(true)`).
#[cfg(feature = "vera")]
async fn serve_backup_until_active(standby: &mut BackupStandby<'_>) -> Result<bool> {
    let mut active_rx = standby.desk.subscribe_active();
    report_standby(standby, "backup").await?;
    tracing::info!("gents server is running in shared-home backup standby");
    if *standby.shutdown_rx.borrow() {
        return Ok(false);
    }
    if *active_rx.borrow() {
        return Ok(true);
    }
    nuclei::select! {
        biased;
        _ = standby.shutdown_rx.wait_for(|stopping| *stopping) => Ok(false),
        changed = active_rx.wait_for(|active| *active) => {
            if changed.is_ok() {
                tracing::info!("shared home backup promoted to active; starting agent runtime");
                Ok(true)
            } else {
                Ok(false)
            }
        }
    }
}

/// How the account's other devices reach this device's shared home: its
/// node listens on the interface the peer transport binds, when that is not
/// loopback, and is dialed at the address `--reach-me-at` states instead.
fn stated_reach(
    args: &ServeArgs,
    p2p_transport: P2pTransportArg,
) -> gents_shared_home::StatedReach {
    gents_shared_home::StatedReach {
        interface: args
            .p2p_bind_addr
            .filter(|interface| p2p_transport != P2pTransportArg::None && !interface.is_loopback()),
        address: args.reach_me_at,
    }
}

/// On a shared home, record the hub this device runs, or that it runs none,
/// in the home's device list, and return the hubs the list names. None for a
/// home that is not shared.
async fn shared_home_hubs(
    data_dir: &Path,
    own_node: &str,
    hub: Option<&gents_shared_home::device_hub::DeviceHub>,
) -> Result<Vec<String>> {
    use gents_shared_home::{list_own_hub, listed_hubs, recorded_devices};
    let data_dir = data_dir.to_path_buf();
    let own_node = own_node.to_owned();
    let ticket = hub.map(|hub| hub.ticket().to_owned());
    nuclei::task::spawn_blocking(move || {
        if recorded_devices(&data_dir)?.is_empty() {
            if let Some(ticket) = ticket.as_deref() {
                tracing::info!(ticket, "relaying for other devices");
            }
            return Ok(Vec::new());
        }
        list_own_hub(&data_dir, &own_node, ticket)?;
        Ok(listed_hubs(&data_dir)?)
    })
    .await
}

fn server_p2p_key_path(home_dir: &Path, args: &ServeArgs) -> Result<PathBuf> {
    let path = args
        .p2p_secret_key_path
        .clone()
        .unwrap_or_else(|| default_p2p_secret_key_path(home_dir));
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating P2P key directory {}", parent.display()))?;
    }
    Ok(path)
}

fn resolve_server_p2p_config(
    home_dir: &Path,
    args: &ServeArgs,
    p2p_transport: P2pTransportArg,
    listed_hubs: &[String],
) -> Result<Option<defra_node::PincConfig>> {
    if p2p_transport == P2pTransportArg::None {
        return Ok(None);
    }

    gents_service::network_settings::validate_p2p_hubs(&args.p2p_hubs)?;

    let max_pending_dags = args
        .p2p_max_pending_dags
        .unwrap_or(crate::defaults::DEFAULT_P2P_MAX_PENDING_DAGS);
    let max_concurrent_push_tasks = args
        .p2p_max_concurrent_push_tasks
        .unwrap_or(crate::defaults::DEFAULT_P2P_MAX_CONCURRENT_PUSH_TASKS);
    let max_concurrent_dag_fetches = args
        .p2p_max_concurrent_dag_fetches
        .unwrap_or(crate::defaults::DEFAULT_P2P_MAX_CONCURRENT_DAG_FETCHES);
    let rate_limit_burst = args
        .p2p_rate_limit_burst
        .unwrap_or(crate::defaults::DEFAULT_P2P_RATE_LIMIT_BURST);
    let rate_limit_rate = args
        .p2p_rate_limit_rate
        .unwrap_or(crate::defaults::DEFAULT_P2P_RATE_LIMIT_RATE);
    validate_p2p_admission_config(
        max_pending_dags,
        max_concurrent_push_tasks,
        max_concurrent_dag_fetches,
        rate_limit_burst,
        rate_limit_rate,
    )?;

    let secret_key_path = server_p2p_key_path(home_dir, args)?;
    Ok(Some(defra_node::PincConfig {
        sync: defra_node::SyncTuning {
            max_concurrent_dag_fetches,
            max_concurrent_push_tasks,
            rate_limit_burst,
            rate_limit_rate,
            max_doc_sync_request_doc_ids: p2p::sync::DEFAULT_MAX_DOC_SYNC_REQUEST_DOC_IDS,
            max_pending_dags,
            replicator_retry_intervals: None,
            ..Default::default()
        },
        ..home_pinc_config(
            home_dir,
            secret_key_path,
            args.p2p_bind_addr,
            args.p2p_port,
            args.p2p_public_addrs.clone(),
            gents_shared_home::device_hub::node_hubs(&args.p2p_hubs, listed_hubs),
        )?
    }))
}

#[cfg(feature = "vera")]
pub fn offline_device_channel_config(
    home: &Path,
    data: &Path,
    node_did: &str,
    device: &str,
) -> Result<Option<defra_node::PincConfig>> {
    if !gents_shared_home::recorded_devices(data)?
        .iter()
        .any(|recorded| recorded.key == device && recorded.node != node_did)
    {
        return Ok(None);
    }
    let settings = gents_service::network_settings::NetworkSettings::read(home)?;
    let listed = gents_shared_home::listed_hubs(data)?;
    Ok(Some(home_pinc_config(
        home,
        default_p2p_secret_key_path(home),
        settings.p2p_bind_addr,
        settings.p2p_port,
        settings.p2p_public_addrs,
        gents_shared_home::device_hub::node_hubs(&settings.p2p_hubs, &listed),
    )?))
}

#[cfg(feature = "vera")]
pub fn offline_pairing_channel_config(
    home: &Path,
    data: &Path,
    bind: SocketAddr,
) -> Result<defra_node::PincConfig> {
    anyhow::ensure!(
        !bind.ip().is_unspecified() && bind.port() != 0,
        "pairing needs a reachable PINC listen address"
    );
    let settings = gents_service::network_settings::NetworkSettings::read(home)?;
    let listed = gents_shared_home::listed_hubs(data)?;
    home_pinc_config(
        home,
        default_p2p_secret_key_path(home),
        Some(bind.ip()),
        Some(bind.port()),
        settings.p2p_public_addrs,
        gents_shared_home::device_hub::node_hubs(&settings.p2p_hubs, &listed),
    )
}

fn refuse_legacy_peer_key(home_dir: &Path, path: &Path) -> Result<()> {
    if gents_store::local::home::is_legacy_peer_key_file(path)
        .with_context(|| format!("inspecting {}", path.display()))?
    {
        let home_p2p = default_p2p_secret_key_path(home_dir);
        let home_hub = home_dir.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME);
        if path == home_p2p || path == home_hub {
            return Err(
                gents_protocol::operations::install_repair::IncompatibleStore {
                    kind: gents_protocol::operations::install_repair::IncompatibleStoreKind::LegacyPeerKey,
                    data_path: path.to_path_buf(),
                }
                .into(),
            );
        }
        anyhow::bail!(
            "{} is an older 32-byte peer key file which this version cannot load. Nothing in it was changed. Remove or replace that key file to generate a new peer key",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn preflight_peer_keys(home_dir: &Path, custom_key: Option<&Path>) -> Result<()> {
    refuse_legacy_peer_key(home_dir, &default_p2p_secret_key_path(home_dir))?;
    refuse_legacy_peer_key(
        home_dir,
        &home_dir.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME),
    )?;
    if let Some(custom) = custom_key {
        refuse_legacy_peer_key(home_dir, custom)?;
    }
    Ok(())
}

fn home_pinc_config(
    home_dir: &Path,
    secret_key_path: PathBuf,
    bind_addr: Option<IpAddr>,
    port: Option<u16>,
    public_addrs: Vec<SocketAddr>,
    hubs: Vec<String>,
) -> Result<defra_node::PincConfig> {
    refuse_legacy_peer_key(home_dir, &secret_key_path)?;
    Ok(defra_node::PincConfig {
        bind: SocketAddr::new(
            bind_addr.unwrap_or(IpAddr::V4(Ipv4Addr::LOCALHOST)),
            port.unwrap_or(0),
        ),
        public_addrs,
        allowlist: defra_node::defra_pinc::PincAllowlistConfig::AcceptAll,
        hubs,
        secret_key_path: Some(secret_key_path),
        peer_key: defra_node::PeerKeySource::File,
        load_persisted_collections: true,
        rebroadcast_on_merge: false,
        ..Default::default()
    })
}

/// Upper bound matching `nuclei::sync::Semaphore::MAX_PERMITS` (`usize::MAX >> 3`).
/// Worker counts flow into `Semaphore::new` and panic above this.
const MAX_P2P_SEMAPHORE_PERMITS: usize = usize::MAX >> 3;
const MAX_P2P_METRICS_GAUGE: usize = i64::MAX as usize;

/// Reject degenerate or unrepresentable admission values before the node starts.
/// Upstream clamps some zeros to `1`, but an explicit zero is almost always an
/// operator footgun. Huge values can panic `Semaphore::new` or wrap i64 metrics.
fn validate_p2p_admission_config(
    max_pending_dags: usize,
    max_concurrent_push_tasks: usize,
    max_concurrent_dag_fetches: usize,
    rate_limit_burst: u32,
    rate_limit_rate: f64,
) -> Result<()> {
    if max_pending_dags == 0 {
        anyhow::bail!("--p2p-max-pending-dags must be > 0");
    }
    if max_pending_dags > MAX_P2P_METRICS_GAUGE {
        anyhow::bail!(
            "--p2p-max-pending-dags must be <= {MAX_P2P_METRICS_GAUGE} (metrics gauge limit)"
        );
    }
    if max_concurrent_push_tasks == 0 {
        anyhow::bail!("--p2p-max-concurrent-push-tasks must be > 0");
    }
    if max_concurrent_push_tasks > MAX_P2P_SEMAPHORE_PERMITS {
        anyhow::bail!(
            "--p2p-max-concurrent-push-tasks must be <= {MAX_P2P_SEMAPHORE_PERMITS} (tokio Semaphore::MAX_PERMITS)"
        );
    }
    if max_concurrent_dag_fetches == 0 {
        anyhow::bail!("--p2p-max-concurrent-dag-fetches must be > 0");
    }
    if max_concurrent_dag_fetches > MAX_P2P_SEMAPHORE_PERMITS {
        anyhow::bail!(
            "--p2p-max-concurrent-dag-fetches must be <= {MAX_P2P_SEMAPHORE_PERMITS} (tokio Semaphore::MAX_PERMITS)"
        );
    }
    if rate_limit_burst == 0 {
        anyhow::bail!("--p2p-rate-limit-burst must be > 0");
    }
    if !rate_limit_rate.is_finite() || rate_limit_rate <= 0.0 {
        anyhow::bail!("--p2p-rate-limit-rate must be a finite value > 0");
    }
    Ok(())
}

fn log_p2p_admission_config(config: &defra_node::PincConfig) {
    tracing::info!(
        max_pending_dags = config.sync.max_pending_dags,
        max_concurrent_push_tasks = config.sync.max_concurrent_push_tasks,
        max_concurrent_dag_fetches = config.sync.max_concurrent_dag_fetches,
        rate_limit_burst = config.sync.rate_limit_burst,
        rate_limit_rate = config.sync.rate_limit_rate,
        "P2P admission configuration"
    );
}

fn p2p_admission_state(config: &defra_node::PincConfig) -> P2pAdmissionState {
    P2pAdmissionState {
        max_pending_dags: config.sync.max_pending_dags,
        max_concurrent_push_tasks: config.sync.max_concurrent_push_tasks,
        max_concurrent_dag_fetches: config.sync.max_concurrent_dag_fetches,
        rate_limit_burst: config.sync.rate_limit_burst,
        rate_limit_rate: config.sync.rate_limit_rate,
    }
}

async fn load_local_server_p2p_status(
    node: &EmbeddedNode,
    transport: P2pTransportArg,
    admission: Option<Value>,
) -> Result<Value> {
    let admission = admission.unwrap_or(Value::Null);
    match transport {
        P2pTransportArg::None => Ok(json!({
            "enabled": false,
            "p2p_transport": transport.as_str(),
            "p2p_peer_id": Value::Null,
            "p2p_listen_addresses": [],
            "p2p_connected_peers": [],
            "p2p_admission": admission,
        })),
        P2pTransportArg::Pinc => {
            let p2p = gents_store::node_access::operations(node).ok_or_else(|| {
                anyhow::anyhow!(
                    "P2P transport was requested but is not available on the embedded node"
                )
            })?;
            let peer_id = p2p
                .local_peer_id()
                .await
                .context("loading local P2P peer id from the embedded node")?;
            let listen_addresses = p2p
                .listen_addresses()
                .await
                .context("loading local P2P listen addresses from the embedded node")?;
            let connected_peers = p2p
                .connected_peers()
                .await
                .context("loading connected P2P peers from the embedded node")?;
            Ok(json!({
                "enabled": true,
                "p2p_transport": transport.as_str(),
                "p2p_peer_id": peer_id,
                "p2p_listen_addresses": listen_addresses,
                "p2p_connected_peers": connected_peers,
                "p2p_admission": admission,
            }))
        }
    }
}

const P2P_BIND_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const P2P_BIND_POLL_INTERVAL: Duration = Duration::from_millis(50);

/// Waits for the embedded PINC transport to publish listen addresses before
/// external HTTP routes open, so callers that poll `/status` until HTTP 200
/// and immediately query `p2p status` do not observe a transient unbound state.
async fn wait_for_p2p_transport_bind(node: &EmbeddedNode, transport: P2pTransportArg) {
    if transport != P2pTransportArg::Pinc {
        return;
    }
    let Some(p2p) = gents_store::node_access::operations(node) else {
        tracing::warn!(
            "PINC P2P transport was requested but operations are unavailable on the embedded node"
        );
        return;
    };
    let _ = wait_for_p2p_listen_addresses_within(
        || async {
            p2p.listen_addresses()
                .await
                .context("loading local P2P listen addresses from the embedded node")
        },
        P2P_BIND_WAIT_TIMEOUT,
        P2P_BIND_POLL_INTERVAL,
    )
    .await;
}

async fn wait_for_p2p_listen_addresses_within<F, Fut>(
    mut fetch_listen_addresses: F,
    timeout: Duration,
    poll_interval: Duration,
) -> Vec<String>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Vec<String>>>,
{
    let deadline = nuclei::time::Instant::now() + timeout;
    let mut last_error: Option<String> = None;
    loop {
        match nuclei::time::timeout_at(deadline, fetch_listen_addresses()).await {
            Ok(Ok(listen_addresses)) if !listen_addresses.is_empty() => {
                return listen_addresses;
            }
            Ok(Ok(_)) => {
                last_error = None;
            }
            Ok(Err(error)) => {
                last_error = Some(format!("{error:#}"));
            }
            Err(_) => {
                tracing::warn!(
                    timeout_ms = timeout.as_millis() as u64,
                    last_error = last_error.as_deref(),
                    "PINC P2P transport did not publish listen addresses before deadline"
                );
                return Vec::new();
            }
        }
        let now = nuclei::time::Instant::now();
        if now >= deadline {
            tracing::warn!(
                timeout_ms = timeout.as_millis() as u64,
                last_error = last_error.as_deref(),
                "PINC P2P transport did not publish listen addresses before deadline"
            );
            return Vec::new();
        }
        nuclei::time::sleep(poll_interval.min(deadline.saturating_duration_since(now))).await;
    }
}

fn resolve_default_tool_root(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(path) = explicit {
        return Ok(path.to_path_buf());
    }

    std::env::current_dir()
        .ok()
        .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
        .ok_or_else(|| anyhow::anyhow!("unable to determine a default tool root for local tools"))
}

fn p2p_intervals(args: &ServeArgs) -> P2pIntervals {
    P2pIntervals::with_overrides(args.p2p_sweep_ms.map(Duration::from_millis))
}

fn store_memory(args: &ServeArgs) -> Result<StoreMemory> {
    let preset = match args.store_memory.unwrap_or_default() {
        StoreMemoryArg::Server => StoreMemory::SERVER,
        StoreMemoryArg::Desktop => StoreMemory::DESKTOP,
        StoreMemoryArg::Eval => StoreMemory::EVAL,
    };
    Ok(StoreMemory {
        block_cache_bytes: mib_or(
            args.block_cache_mb,
            "--block-cache-mb",
            preset.block_cache_bytes,
        )?,
        write_buffer_bytes: mib_or(
            args.write_buffer_mb,
            "--write-buffer-mb",
            preset.write_buffer_bytes,
        )?,
        write_buffers: args.write_buffers.map_or(preset.write_buffers, usize::from),
        compaction_workers: preset.compaction_workers,
        defradb_workers: preset.defradb_workers,
    })
}

fn mib_or(mib: Option<u64>, flag: &str, preset: usize) -> Result<usize> {
    let Some(mib) = mib else {
        return Ok(preset);
    };
    usize::try_from(mib)
        .ok()
        .and_then(|mib| mib.checked_mul(1024 * 1024))
        .with_context(|| format!("{flag} {mib} exceeds the addressable size"))
}

#[cfg(all(test, unix))]
mod server_key_tests {
    use super::*;
    use crate::test_support::cli::{Cli, Command};
    use clap::Parser;

    fn parse_server(extra: &[&str]) -> ServeArgs {
        let mut argv = vec!["gents", "server"];
        argv.extend_from_slice(extra);
        let cli = Cli::try_parse_from(argv).expect("server should parse");
        match cli.command {
            Some(Command::Server(args)) => args,
            _ => panic!("expected `server`"),
        }
    }

    #[test]
    fn an_always_on_device_names_where_it_relays() {
        assert_eq!(parse_server(&[]).always_on, None);
        assert_eq!(
            parse_server(&["--always-on", "0.0.0.0:9172"]).always_on,
            Some("0.0.0.0:9172".parse().unwrap())
        );
        let refusal = |address: &str| match Cli::try_parse_from([
            "gents",
            "server",
            "--always-on",
            address,
        ]) {
            Ok(_) => panic!("{address} is refused"),
            Err(error) => error.to_string(),
        };
        for refused in ["0.0.0.0:0", "127.0.0.1:0", "[::]:0", "0.0.0.0"] {
            assert!(refusal(refused).contains("--always-on"), "{refused}");
        }
        let error = refusal("0.0.0.0:0");
        assert!(error.contains("needs a fixed port"), "{error}");
    }

    #[test]
    fn a_device_states_where_its_other_devices_reach_it() {
        use gents_shared_home::StatedReach;

        assert_eq!(
            stated_reach(&parse_server(&[]), P2pTransportArg::Pinc),
            StatedReach::default()
        );
        assert_eq!(
            stated_reach(
                &parse_server(&["--p2p-bind-addr", "127.0.0.1"]),
                P2pTransportArg::Pinc
            ),
            StatedReach::default()
        );
        let stated = stated_reach(
            &parse_server(&[
                "--p2p-bind-addr",
                "192.0.2.4",
                "--reach-me-at",
                "203.0.113.9:7400",
            ]),
            P2pTransportArg::Pinc,
        );
        assert_eq!(
            stated,
            StatedReach {
                interface: Some("192.0.2.4".parse().unwrap()),
                address: Some("203.0.113.9:7400".parse().unwrap()),
            }
        );
        assert_eq!(
            stated_reach(
                &parse_server(&["--p2p-bind-addr", "192.0.2.4"]),
                P2pTransportArg::None,
            )
            .interface,
            None
        );

        let mut filled = parse_server(&["--reach-me-at", "203.0.113.9:7400"]);
        let persisted = gents_service::network_settings::NetworkSettings {
            reach_me_at: Some("198.51.100.2:7400".parse().unwrap()),
            ..Default::default()
        };
        filled.fill_unset_network(&persisted);
        assert_eq!(
            filled.reach_me_at,
            Some("203.0.113.9:7400".parse().unwrap())
        );
        let mut unset = parse_server(&[]);
        unset.fill_unset_network(&persisted);
        assert_eq!(unset.reach_me_at, persisted.reach_me_at);

        for refused in ["0.0.0.0:7400", "203.0.113.9:0", "203.0.113.9"] {
            let error = match Cli::try_parse_from(["gents", "server", "--reach-me-at", refused]) {
                Ok(_) => panic!("{refused} is refused"),
                Err(error) => error.to_string(),
            };
            assert!(error.contains("--reach-me-at"), "{refused}: {error}");
        }
    }

    #[test]
    fn the_p2p_sweep_flag_defaults_overrides_and_refuses_zero() {
        assert_eq!(p2p_intervals(&parse_server(&[])), P2pIntervals::default());
        assert_eq!(
            p2p_intervals(&parse_server(&["--p2p-sweep-ms", "500"])).sweep,
            Duration::from_millis(500)
        );
        assert!(Cli::try_parse_from(["gents", "server", "--p2p-sweep-ms", "0"]).is_err());
    }

    #[test]
    fn an_advertised_graphql_url_must_be_reachable_from_another_device() {
        for url in [
            "https://runtime.example/api/v0/graphql",
            "https://runtime.example/runtime/api/v0/graphql",
            "http://192.168.1.2:9191/api/v0/graphql",
        ] {
            assert_eq!(
                parse_server(&["--advertise-graphql-url", url])
                    .advertise_graphql_url
                    .as_deref(),
                Some(url)
            );
        }
        for url in [
            "http://127.0.0.1:9191/api/v0/graphql",
            "http://[::1]/api/v0/graphql",
            "http://0.0.0.0/api/v0/graphql",
            "http://localhost/api/v0/graphql",
            "https://user:secret@runtime.example/api/v0/graphql",
            "https://runtime.example/api/v0/graphql?token=secret",
            "https://runtime.example/status",
            "https://runtime.example/graphql",
            "https://runtime.example/api/v1/graphql",
            "https://runtime.example/api/v0/graphql/extra",
        ] {
            assert!(
                Cli::try_parse_from(["gents", "server", "--advertise-graphql-url", url]).is_err(),
                "{url}"
            );
        }
    }

    #[test]
    fn p2p_transport_is_read_from_the_environment_when_the_flag_is_absent() {
        let empty = gents_service::network_settings::NetworkSettings::default();
        let persisted_none = gents_service::network_settings::NetworkSettings {
            p2p_transport: Some(P2pTransportArg::None),
            ..Default::default()
        };
        {
            let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
            let unset = parse_server(&[]);
            assert_eq!(unset.p2p_transport, None);
            assert_eq!(
                unset.resolve_p2p_transport(&empty, None),
                P2pTransportArg::Pinc
            );
            assert_eq!(
                unset.resolve_p2p_transport(&persisted_none, None),
                P2pTransportArg::None
            );
            let cli_override = parse_server(&["--p2p-transport", "pinc"]);
            assert_eq!(
                cli_override.resolve_p2p_transport(&persisted_none, None),
                P2pTransportArg::Pinc
            );
        }
        {
            let _none = gents_store::test_support::EnvVarGuard::set("GENTS_P2P_TRANSPORT", "none");
            assert_eq!(
                parse_server(&[]).resolve_p2p_transport(&empty, None),
                P2pTransportArg::None
            );
        }
        {
            let _pinc = gents_store::test_support::EnvVarGuard::set("GENTS_P2P_TRANSPORT", "pinc");
            assert_eq!(
                parse_server(&[]).resolve_p2p_transport(&persisted_none, None),
                P2pTransportArg::Pinc
            );
            assert_eq!(
                parse_server(&["--p2p-transport", "none"]).resolve_p2p_transport(&empty, None),
                P2pTransportArg::None
            );
        }
    }

    #[test]
    fn store_memory_flags_override_their_preset_and_refuse_zero() {
        assert_eq!(
            store_memory(&parse_server(&[])).unwrap(),
            StoreMemory::SERVER
        );
        assert_eq!(
            store_memory(&parse_server(&["--store-memory", "desktop"])).unwrap(),
            StoreMemory::DESKTOP
        );
        assert_eq!(
            store_memory(&parse_server(&["--store-memory", "eval"])).unwrap(),
            StoreMemory::EVAL
        );
        assert_eq!(
            store_memory(&parse_server(&[
                "--store-memory",
                "desktop",
                "--block-cache-mb",
                "128",
                "--write-buffer-mb",
                "4",
                "--write-buffers",
                "3",
            ]))
            .unwrap(),
            StoreMemory {
                block_cache_bytes: 128 * 1024 * 1024,
                write_buffer_bytes: 4 * 1024 * 1024,
                write_buffers: 3,
                ..StoreMemory::DESKTOP
            }
        );
        for flag in ["--block-cache-mb", "--write-buffer-mb", "--write-buffers"] {
            assert!(
                Cli::try_parse_from(["gents", "server", flag, "0"]).is_err(),
                "{flag}"
            );
        }
        assert_eq!(
            <StoreMemoryArg as clap::ValueEnum>::from_str(
                gents_service::native_service::DESKTOP_STORE_MEMORY,
                false
            ),
            Ok(StoreMemoryArg::Desktop)
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_older_insecure_home_key_exits_with_the_insecure_key_status() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let key = temp.path().join("keys").join("local.key");
        gents_store::identity::load_or_create_file_identity(&key).unwrap();
        fs::set_permissions(&key, fs::Permissions::from_mode(0o644)).unwrap();
        let args = parse_server(&["--key-path", key.to_str().unwrap()]);

        let error = match resolve_server_identity(&args, None, temp.path(), "local") {
            Ok(_) => panic!("an insecure key must not load"),
            Err(error) => error,
        };
        let store =
            gents_store::local::storage_backend::incompatible_store(error.as_ref(), Path::new(""))
                .expect("typed refusal");
        assert_eq!(
            store.kind,
            gents_protocol::operations::install_repair::IncompatibleStoreKind::InsecureKey
        );
        assert_eq!(
            gents_service::native_service::incompatible_store_exit_code(store.kind),
            gents_service::native_service::INSECURE_KEY_EXIT_CODE
        );
        assert_eq!(
            fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o644
        );
    }

    #[test]
    fn a_legacy_32_byte_p2p_key_exits_with_the_incompatible_store_status() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let key = home.join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME);
        let original = [0x11_u8; 32];
        fs::write(&key, original).unwrap();
        let args = parse_server(&[]);

        let error = preflight_peer_keys(home, args.p2p_secret_key_path.as_deref())
            .expect_err("legacy 32-byte home key must be refused");
        let store =
            gents_store::local::storage_backend::incompatible_store(error.as_ref(), Path::new(""))
                .expect("typed refusal");
        assert_eq!(
            store.kind,
            gents_protocol::operations::install_repair::IncompatibleStoreKind::LegacyPeerKey
        );
        assert_eq!(
            gents_service::native_service::incompatible_store_exit_code(store.kind),
            gents_service::native_service::INCOMPATIBLE_STORE_EXIT_CODE
        );
        assert_eq!(fs::read(&key).unwrap(), original);
        assert!(!home
            .join(gents_store::local::home::P2P_SECRET_KEY_LOCK_FILE_NAME)
            .exists());
    }

    #[test]
    fn a_legacy_32_byte_hub_key_is_refused_before_p2p_key_creation() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path();
        let hub_key = home.join(gents_store::local::home::HUB_SECRET_KEY_FILE_NAME);
        let original = [0x22_u8; 32];
        fs::write(&hub_key, original).unwrap();
        let args = parse_server(&["--always-on", "127.0.0.1:9999"]);

        let error = preflight_peer_keys(home, args.p2p_secret_key_path.as_deref())
            .expect_err("legacy 32-byte hub key must be refused before startup");
        let store =
            gents_store::local::storage_backend::incompatible_store(error.as_ref(), Path::new(""))
                .expect("typed refusal");
        assert_eq!(
            store.kind,
            gents_protocol::operations::install_repair::IncompatibleStoreKind::LegacyPeerKey
        );
        assert_eq!(fs::read(&hub_key).unwrap(), original);
        assert!(!home
            .join(gents_store::local::home::P2P_SECRET_KEY_FILE_NAME)
            .exists());
        assert!(!home
            .join(gents_store::local::home::HUB_SECRET_KEY_LOCK_FILE_NAME)
            .exists());
    }

    #[test]
    fn a_legacy_32_byte_custom_key_refusal_never_suggests_deleting_its_parent_dir() {
        let home_dir = tempfile::tempdir().unwrap();
        let external_dir = tempfile::tempdir().unwrap();
        let custom = external_dir.path().join("custom.key");
        let original = [0x33_u8; 32];
        fs::write(&custom, original).unwrap();
        let args = parse_server(&["--p2p-secret-key-path", custom.to_str().unwrap()]);

        let error = preflight_peer_keys(home_dir.path(), args.p2p_secret_key_path.as_deref())
            .expect_err("legacy 32-byte custom key must be refused");
        assert!(
            gents_store::local::storage_backend::incompatible_store(error.as_ref(), Path::new(""))
                .is_none(),
            "external key must not produce home-level rm -rf advice"
        );
        let text = error.to_string();
        assert!(text.contains(&custom.display().to_string()), "{text}");
        assert!(!text.contains("rm -rf"), "{text}");
        assert_eq!(fs::read(&custom).unwrap(), original);
    }

    #[test]
    fn recovery_flags_and_env_parse_on_server_args() {
        {
            let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_RECOVERY_MODE");
            let default_args = parse_server(&[]);
            assert!(!default_args.recovery);
            assert!(!default_args.recovery_allow_p2p);

            let explicit = parse_server(&["--recovery", "--recovery-allow-p2p"]);
            assert!(explicit.recovery);
            assert!(explicit.recovery_allow_p2p);
        }
        {
            let _env = gents_store::test_support::EnvVarGuard::set("GENTS_RECOVERY_MODE", "true");
            let from_env = parse_server(&[]);
            assert!(from_env.recovery);
            assert!(!from_env.recovery_allow_p2p);
        }
        {
            let _env = gents_store::test_support::EnvVarGuard::set("GENTS_RECOVERY_MODE", "false");
            let from_env_false = parse_server(&[]);
            assert!(!from_env_false.recovery);
            let cli_override = parse_server(&["--recovery"]);
            assert!(cli_override.recovery);
        }
    }

    #[test]
    fn host_recovery_fence_enforces_subsystem_matrix() {
        use gents_service::boot_sentinel::{BootPosture, RecoveryCause};
        let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
        let network = gents_service::network_settings::NetworkSettings::default();

        let normal_args = parse_server(&["--enable-mcp", "--p2p-transport", "pinc"]);
        let normal = resolve_host_recovery_fence(BootPosture::Normal, &normal_args, &network);
        assert!(!normal.in_recovery_mode);
        assert_eq!(normal.p2p_transport, P2pTransportArg::Pinc);
        assert!(!normal.force_meta_only_tools);
        assert!(normal.allow_device_hub);
        assert!(normal.enable_mcp);
        assert!(normal.fenced_subsystems.is_empty());

        let recovery_default = resolve_host_recovery_fence(
            BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            },
            &normal_args,
            &network,
        );
        assert!(recovery_default.in_recovery_mode);
        assert_eq!(recovery_default.p2p_transport, P2pTransportArg::None);
        assert!(recovery_default.force_meta_only_tools);
        assert!(!recovery_default.allow_device_hub);
        assert!(!recovery_default.enable_mcp);
        assert_eq!(
            recovery_default.fenced_subsystems,
            vec![
                "request_claiming",
                "automation",
                "packs_plugins_mcp",
                "p2p_sync",
                "search_indexer_and_embed",
                "voice_and_media",
            ]
        );

        let recovery_p2p_args = parse_server(&[
            "--recovery",
            "--recovery-allow-p2p",
            "--enable-mcp",
            "--p2p-transport",
            "pinc",
        ]);
        let recovery_with_p2p = resolve_host_recovery_fence(
            BootPosture::Recovery {
                cause: RecoveryCause::Manual,
            },
            &recovery_p2p_args,
            &network,
        );
        assert!(recovery_with_p2p.in_recovery_mode);
        assert_eq!(recovery_with_p2p.p2p_transport, P2pTransportArg::Pinc);
        assert!(recovery_with_p2p.force_meta_only_tools);
        assert!(!recovery_with_p2p.allow_device_hub);
        assert!(!recovery_with_p2p.enable_mcp);
        assert_eq!(
            recovery_with_p2p.fenced_subsystems,
            vec![
                "request_claiming",
                "automation",
                "packs_plugins_mcp",
                "search_indexer_and_embed",
                "voice_and_media",
            ]
        );
    }

    #[test]
    fn automatic_staged_migration_is_deferred_in_recovery_mode() {
        use gents_service::boot_sentinel::{BootPosture, RecoveryCause};

        assert!(!should_run_automatic_staged_migration(
            false,
            BootPosture::Recovery {
                cause: RecoveryCause::CrashLoop,
            },
        )
        .expect("no migration needed"));
        assert!(
            should_run_automatic_staged_migration(true, BootPosture::Normal)
                .expect("normal boot allows migration")
        );
        assert!(
            should_run_automatic_staged_migration(true, BootPosture::NormalTrial)
                .expect("normal trial boot allows migration")
        );
        for cause in [RecoveryCause::CrashLoop, RecoveryCause::Manual] {
            let err = should_run_automatic_staged_migration(true, BootPosture::Recovery { cause })
                .expect_err("recovery mode must defer automatic staged migration");
            assert!(
                err.to_string().contains("deferred in Recovery Mode"),
                "unexpected error: {err}"
            );
        }
    }
}

fn clamp_tool_ceiling_bash(
    ceiling: gents_tools::surface::ToolCeiling,
    bash_mode: crate::args::BashModeArg,
) -> gents_tools::surface::ToolCeiling {
    let lsp = ceiling.lsp();
    match (ceiling.bash(), bash_mode) {
        (gents_documents::BashMode::Off, _)
        | (gents_documents::BashMode::ReadOnly, crate::args::BashModeArg::WorkspaceWrite)
        | (_, crate::args::BashModeArg::Unrestricted) => ceiling,
        (_, crate::args::BashModeArg::Off) => {
            let mut policy = gents_tools::surface::ToolPolicySurface::ceiling_with_host_modes(
                ceiling.file_tools(),
                gents_documents::BashMode::Off,
            );
            policy.lsp = lsp;
            ceiling.with_policy(policy)
        }
        (gents_documents::BashMode::Unrestricted, crate::args::BashModeArg::WorkspaceWrite) => {
            let mut policy = gents_tools::surface::ToolPolicySurface::ceiling_with_host_modes(
                ceiling.file_tools(),
                gents_documents::BashMode::Unrestricted,
            );
            policy.lsp = lsp;
            policy.bash.execution_mode =
                gents_session::command_policy::CommandExecutionMode::WorkspaceWrite;
            ceiling.with_policy(policy)
        }
    }
}

#[cfg(test)]
mod shim_host_tests {
    use super::*;

    const READINESS_DEADLINE: &str = "readiness deadline";

    #[cfg(feature = "vera")]
    #[nuclei::test]
    async fn agent_drain_keeps_the_relay_until_node_shutdown() -> Result<()> {
        let edge = gents_store::test_support::test_edge();
        let directory = tempfile::tempdir()?;
        let hub = gents_shared_home::device_hub::run_device_hub(
            &edge,
            &directory.path().join("hub.key"),
            "127.0.0.1:0".parse()?,
            [],
        )
        .await?;
        let node = Arc::new(crate::test_support::fixture_node_builder().build().await?);
        let access = gents_store::config_client::ConfigAccess::local(node.clone());
        let mut runtime = ServeRuntime::new(edge).retain_shutdown_owner(node.clone(), access);
        runtime.hub_watch = Some(hub.watch_membership(node.clone(), None));
        runtime.finish(Ok(())).await?;
        let (stop, task) = runtime.hub_watch.as_ref().expect("relay during handover");
        assert!(!stop.is_closed() && !task.is_finished());
        runtime.shutdown_node(true).await;
        assert!(runtime.hub_watch.is_none() && node.is_shutdown());
        Ok(())
    }

    async fn probe_startup_readiness(
        input: &gents_lean_vocab::families::startup_readiness_observe_outcome::ObserveInput<String>,
        release_readiness: bool,
    ) -> (bool, Result<()>) {
        let mut runtime = ServeRuntime::new(gents_store::test_support::test_edge());
        let shutdown = runtime.shutdown_tx.clone();
        let join_kind = input.join.kind.clone();
        let failure = input.join.message.clone().unwrap_or_default();
        let pending_join = join_kind == "pending";
        runtime.start(move |mut stop| async move {
            match join_kind.as_str() {
                "pending" => {
                    let _ = stop.changed().await;
                    Ok(())
                }
                "clean" => Ok(()),
                "failed" => Err(anyhow::anyhow!(failure)),
                other => panic!("unknown join case {other}"),
            }
        });
        if !pending_join {
            while !runtime.handle.as_ref().is_some_and(edge::Task::is_finished) {
                nuclei::task::yield_now().await;
            }
        }
        let initial = if input.shutting_down {
            ProcessLifecycleState::ShuttingDown
        } else {
            ProcessLifecycleState::Ready
        };
        let (_process_tx, mut process_rx) = watch::channel(initial);
        let ready = input.readiness;
        let deadline = input.deadline;
        let (release, released) = nuclei::sync::oneshot::channel::<()>();
        let mut wait = Box::pin(await_startup_readiness(
            &mut runtime,
            &mut process_rx,
            async move {
                if ready {
                    Ok(())
                } else if deadline {
                    Err(anyhow::anyhow!(READINESS_DEADLINE))
                } else {
                    released.await.expect("readiness release is held");
                    Ok(())
                }
            },
        ));
        let observed = match futures::poll!(wait.as_mut()) {
            std::task::Poll::Ready(result) => (false, result),
            std::task::Poll::Pending => {
                let mut settled = None;
                if release_readiness {
                    release.send(()).expect("readiness is awaited");
                    if let std::task::Poll::Ready(result) = futures::poll!(wait.as_mut()) {
                        settled = Some(result);
                    }
                }
                match settled {
                    Some(result) => (true, result),
                    None => {
                        shutdown.send_replace(true);
                        (true, wait.as_mut().await)
                    }
                }
            }
        };
        drop(wait);
        shutdown.send_replace(true);
        runtime.join().await.unwrap();
        observed
    }

    fn premature_exit() -> String {
        format!(
            "{:#}",
            runtime_exit_before_readiness::<()>(Ok(())).unwrap_err()
        )
    }

    #[nuclei::test]
    async fn startup_readiness_preserves_runtime_exit_cases() {
        let failed_context = runtime_exit_before_readiness::<()>(Err(anyhow::anyhow!("runtime")))
            .unwrap_err()
            .to_string();
        for case in
            gents_lean_vocab::families::startup_readiness_observe_outcome::cases::<String, String>()
        {
            let input = &case.input;
            let (kind, message) = match probe_startup_readiness(input, true).await {
                (false, Ok(())) => ("ready", None),
                (false, Err(error)) if format!("{error:#}") == premature_exit() => {
                    ("premature", None)
                }
                (false, Err(error)) if error.to_string() == failed_context => {
                    ("failed", Some(error.root_cause().to_string()))
                }
                (false, Err(error)) if format!("{error:#}") == READINESS_DEADLINE => {
                    ("timeout", None)
                }
                (false, Err(error)) => {
                    panic!("{}: unclassified startup error {error:#}", input.name)
                }
                (true, Ok(())) => ("wait", None),
                (true, Err(error)) => {
                    assert_eq!(format!("{error:#}"), premature_exit(), "{}", input.name);
                    ("await_join", None)
                }
            };
            if matches!(kind, "wait" | "await_join") {
                let (pending, stopped) = probe_startup_readiness(input, false).await;
                assert!(pending, "{}", input.name);
                assert_eq!(
                    format!("{:#}", stopped.unwrap_err()),
                    premature_exit(),
                    "{}",
                    input.name
                );
            }
            case.check(
                gents_lean_vocab::families::startup_readiness_observe_outcome::ObserveOutput {
                    kind: kind.to_owned(),
                    message,
                },
            );
        }
    }

    /// macOS lets the loopback bind succeed beside a wildcard listener; Linux refuses the bind itself.
    #[nuclei::test]
    async fn preflight_refuses_a_port_another_program_holds_on_a_wildcard_address() {
        let listener = std::net::TcpListener::bind((std::net::Ipv6Addr::UNSPECIFIED, 0))
            .expect("bind wildcard listener");
        let port = listener.local_addr().expect("listener address").port();

        let error = preflight_embedded_http_bind(SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port))
            .await
            .expect_err("a port another program holds must not be shared");

        let message = format!("{error:#}");
        assert!(
            message.contains(&port.to_string()) && message.contains("--http-port"),
            "unexpected diagnostic: {message}"
        );
    }

    #[nuclei::test]
    async fn embedded_http_probe_rejects_an_unrelated_listener() {
        let (addr, server) = gents_store::test_support::spawn_test_router(
            Router::new().route("/probe", get(|| async { "wrong-instance" })),
        )
        .await;

        let error = wait_for_embedded_http_bind(addr, "/probe", "expected-instance")
            .await
            .expect_err("unrelated listener must not satisfy readiness");
        assert!(
            error.to_string().contains("another service may own"),
            "unexpected diagnostic: {error:#}"
        );

        server.abort();
        let _ = server.join().await;
    }

    #[test]
    fn clamp_tool_ceiling_bash_never_widens_meta_only_or_readonly() {
        let root = std::path::Path::new("/tmp/workspace");
        let meta = gents_tools::surface::ToolCeiling::meta_only();
        for mode in [
            crate::args::BashModeArg::Off,
            crate::args::BashModeArg::WorkspaceWrite,
            crate::args::BashModeArg::Unrestricted,
        ] {
            assert_eq!(
                clamp_tool_ceiling_bash(meta.clone(), mode).bash(),
                gents_documents::BashMode::Off
            );
        }

        let readonly = gents_tools::surface::ToolCeiling::readonly();
        assert_eq!(
            clamp_tool_ceiling_bash(readonly.clone(), crate::args::BashModeArg::WorkspaceWrite)
                .bash(),
            gents_documents::BashMode::ReadOnly
        );
        assert_eq!(
            clamp_tool_ceiling_bash(readonly.clone(), crate::args::BashModeArg::Unrestricted)
                .bash(),
            gents_documents::BashMode::ReadOnly
        );
        assert_eq!(
            clamp_tool_ceiling_bash(readonly, crate::args::BashModeArg::Off).bash(),
            gents_documents::BashMode::Off
        );

        let readwrite = gents_tools::surface::ToolCeiling::readwrite(root);
        assert_eq!(
            clamp_tool_ceiling_bash(readwrite.clone(), crate::args::BashModeArg::Off).bash(),
            gents_documents::BashMode::Off
        );
        assert_eq!(
            clamp_tool_ceiling_bash(readwrite, crate::args::BashModeArg::WorkspaceWrite).bash(),
            gents_documents::BashMode::Unrestricted
        );
    }

    #[nuclei::test]
    async fn wait_for_p2p_listen_addresses_retries_empty_and_transient_errors() {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let addresses = wait_for_p2p_listen_addresses_within(
            || {
                let attempt = polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async move {
                    match attempt {
                        0 => Ok(Vec::new()),
                        1 => Err(anyhow::anyhow!("transient probe error")),
                        _ => Ok(vec!["127.0.0.1:9171".to_string()]),
                    }
                }
            },
            Duration::from_secs(2),
            Duration::from_millis(5),
        )
        .await;

        assert_eq!(addresses, vec!["127.0.0.1:9171".to_string()]);
        assert_eq!(polls.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[nuclei::test]
    async fn wait_for_p2p_listen_addresses_returns_on_deadline_when_empty() {
        let polls = std::sync::atomic::AtomicUsize::new(0);
        let addresses = wait_for_p2p_listen_addresses_within(
            || {
                polls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                async { Ok(Vec::new()) }
            },
            Duration::from_millis(100),
            Duration::from_millis(1),
        )
        .await;

        assert!(addresses.is_empty());
        assert!(
            polls.load(std::sync::atomic::Ordering::SeqCst) >= 2,
            "expected multiple polls before deadline expiration"
        );
    }

    #[nuclei::test]
    async fn wait_for_p2p_listen_addresses_bounds_stalled_probe_at_deadline() {
        let addresses = wait_for_p2p_listen_addresses_within(
            std::future::pending::<Result<Vec<String>>>,
            Duration::from_millis(30),
            Duration::from_millis(5),
        )
        .await;

        assert!(addresses.is_empty());
    }

    #[nuclei::test]
    async fn boot_last_error_reads_user_home_log_only_for_default_home() {
        let relative_log = if cfg!(target_os = "macos") {
            Path::new("Library/Logs/gents/runtime-errors.log")
        } else {
            Path::new(".local/state/gents/runtime-errors.log")
        };

        let temp_user_home = tempfile::tempdir().unwrap();
        let user_error_log = temp_user_home.path().join(relative_log);
        fs::create_dir_all(user_error_log.parent().unwrap()).unwrap();
        fs::write(
            &user_error_log,
            "2026-12-28T00:00:00Z INFO starting gents\n\
             Error: earlier transient failure\n\
             2026-12-28T00:01:00Z INFO restarting\n\
             Error: store key unavailable\n",
        )
        .unwrap();

        let default_home = resolve_home_dir(None);
        let default_decoy_log = default_home.join(relative_log);
        fs::create_dir_all(default_decoy_log.parent().unwrap()).unwrap();
        fs::write(&default_decoy_log, "Error: decoy inside default home\n").unwrap();

        let isolated = tempfile::tempdir().unwrap();
        let isolated_home = isolated.path().join("isolated");
        let isolated_decoy_log = isolated_home.join(relative_log);
        fs::create_dir_all(isolated_decoy_log.parent().unwrap()).unwrap();
        fs::write(&isolated_decoy_log, "Error: decoy inside isolated home\n").unwrap();

        let from_default = read_boot_last_error(&default_home, Some(temp_user_home.path())).await;
        let from_default_without_user_home = read_boot_last_error(&default_home, None).await;
        let from_isolated = read_boot_last_error(&isolated_home, Some(temp_user_home.path())).await;

        fs::remove_file(&default_decoy_log).unwrap();

        assert_eq!(from_default.as_deref(), Some("store key unavailable"));
        assert_eq!(from_default_without_user_home, None);
        assert_eq!(from_isolated, None);
    }
}
