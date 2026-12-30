use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, watch};
use nuclei::task::JoinSet;

use super::context::StartupBarrier;
use crate::runtime::agent::reconcile::GenerationSupervisor;
use crate::runtime::agent::Gents;
use crate::runtime::status::RuntimeStatusHandle;
use gents_inference::admission::AdmissionRegistry;
use gents_inference::backends::registry;
use gents_protocol::node_readiness::ReconcilePhase;
use gents_session::mcp::health::ServiceHealthMap;
use gents_tools::surface::ToolRuntimeContext;

mod lifecycle_coordinator;
mod recovery;
mod shutdown;
mod slot_failure_policy;
pub(super) mod snapshot;
pub(super) mod surface_failure_log;
mod tasks;

use self::lifecycle_coordinator::RuntimeLifecycleCoordinator;
use self::recovery::run_and_record_recovery;
use self::shutdown::{shutdown_runtime, OwnedRuntimeTasks};
use self::slot_failure_policy::StartupSlotFailurePolicy;
use self::snapshot::{resolve_startup_snapshot, validate_startup_snapshot};
use self::surface_failure_log::SurfaceFailureLog;
use self::tasks::StartupTasks;

enum BackgroundTaskResult {
    Router(Result<()>),
    ExecutorStatus(Result<()>),
    Reconcile(Result<()>),
    Control(Result<()>),
    BackgroundCompletion(Result<()>),
    SessionSearchIndexer(Result<()>),
    PairingReconcile(Result<()>),
    EnrollmentReconcile(Result<()>),
    RegistryHeartbeat(Result<()>),
    EndpointHeartbeat(Result<()>),
    SessionCommandReconcile(Result<()>),
    ToolControlReconcile(Result<()>),
    DirectoryProjection(Result<()>),
    PackActors(Result<()>),
    PackServices(Result<()>),
}

impl BackgroundTaskResult {
    fn into_result(self) -> Result<()> {
        match self {
            Self::Router(result) => result.context("router task"),
            Self::ExecutorStatus(result) => result.context("executor status task"),
            Self::Reconcile(result) => result.context("generation supervisor task"),
            Self::Control(result) => result.context("control watcher task"),
            Self::BackgroundCompletion(result) => result.context("background completion task"),
            Self::SessionSearchIndexer(result) => result.context("session search indexer task"),
            Self::PairingReconcile(result) => result.context("pairing reconcile task"),
            Self::EnrollmentReconcile(result) => result.context("enrollment reconcile task"),
            Self::RegistryHeartbeat(result) => result.context("registry heartbeat task"),
            Self::EndpointHeartbeat(result) => result.context("endpoint heartbeat task"),
            Self::SessionCommandReconcile(result) => {
                result.context("session command reconcile task")
            }
            Self::ToolControlReconcile(result) => result.context("tool control reconcile task"),
            Self::DirectoryProjection(result) => result.context("directory projection task"),
            Self::PackActors(result) => result.context("pack actors task"),
            Self::PackServices(result) => result.context("pack services reconcile task"),
        }
    }
}

pub(in crate::runtime::agent) async fn run_agent(
    agent: Gents,
    external_shutdown: watch::Receiver<bool>,
) -> Result<()> {
    let schema_check_started = std::time::Instant::now();
    agent.backend_admission.validate(&agent.node).await?;
    gents_store::schema::catalog::ensure_runtime_owned(agent.node.clone())
        .await
        .context("ensure runtime schemas")?;
    tracing::info!(
        stage = "runtime_schema_check",
        elapsed_ms = u64::try_from(schema_check_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "agent startup stage completed"
    );
    let (runtime_status_owner, runtime_status) = RuntimeStatusHandle::start(
        agent.node.clone(),
        agent.node_did().to_string(),
        agent.storage_fault(),
    );
    run_agent_with_runtime_status(
        agent,
        external_shutdown,
        runtime_status_owner,
        runtime_status,
    )
    .await
}

#[cfg(test)]
pub(super) async fn run_agent_with_readiness_writer(
    agent: Gents,
    external_shutdown: watch::Receiver<bool>,
    writer: Arc<dyn crate::runtime::node_readiness_publisher::NodeReadinessWriter>,
    retry_delay: std::time::Duration,
) -> Result<()> {
    gents_store::schema::catalog::ensure_runtime_owned(agent.node.clone())
        .await
        .context("ensure runtime schemas")?;
    let (runtime_status_owner, runtime_status) = RuntimeStatusHandle::start_with_readiness_writer(
        agent.node.clone(),
        agent.node_did().to_string(),
        writer,
        retry_delay,
        agent.storage_fault(),
    );
    run_agent_with_runtime_status(
        agent,
        external_shutdown,
        runtime_status_owner,
        runtime_status,
    )
    .await
}

async fn run_agent_with_runtime_status(
    agent: Gents,
    external_shutdown: watch::Receiver<bool>,
    runtime_status_owner: crate::runtime::status::RuntimeStatusOwner,
    runtime_status: RuntimeStatusHandle,
) -> Result<()> {
    #[cfg(not(test))]
    let admission_gate = super::router::RuntimeAdmissionGate::closed();
    #[cfg(test)]
    let admission_gate = super::router::RuntimeAdmissionGate::closed_with_dispatch_probe(
        agent.router_dispatch_probe.clone(),
    );
    let lifecycle = Arc::new(RuntimeLifecycleCoordinator::new(
        admission_gate.clone(),
        runtime_status.clone(),
        agent.process_state_observer.clone(),
    ));
    let prior_run = match agent.prior_run_observation() {
        Some(observation) => observation,
        None => match crate::runtime::node_readiness_publisher::observe_prior_node_readiness(
            &agent.node,
            agent.node_did(),
        )
        .await
        {
            Ok(observation) => observation,
            Err(error) => {
                tracing::warn!(%error, "could not observe prior node readiness before startup initialization");
                gents_protocol::startup_recovery::PriorRunObservation::unknown()
            }
        },
    };
    let initialized = runtime_status
        .initialize_startup(agent.default_agent_did())
        .await;
    let body_result = match initialized {
        Ok(()) => {
            run_agent_owned(
                agent,
                external_shutdown,
                runtime_status,
                &lifecycle,
                admission_gate,
                prior_run,
            )
            .await
        }
        Err(error) => Err(error.context("initialize runtime agent_config readiness")),
    };

    finish_run_agent(body_result, runtime_status_owner, &lifecycle).await
}

async fn finish_run_agent(
    body_result: Result<()>,
    runtime_status_owner: crate::runtime::status::RuntimeStatusOwner,
    lifecycle: &RuntimeLifecycleCoordinator,
) -> Result<()> {
    let mut teardown_error = lifecycle.finish_run().await.err();
    if let Err(error) = runtime_status_owner.close().await {
        tracing::error!(error = %error, "failed to close runtime agent_config readiness owner");
        if teardown_error.is_none() {
            teardown_error = Some(error);
        }
    }

    match (body_result, teardown_error) {
        (Err(error), Some(teardown_error)) => Err(error.context(format!(
            "runtime status teardown also failed: {teardown_error:#}"
        ))),
        (Err(error), None) => Err(error),
        (Ok(()), Some(error)) => Err(error),
        (Ok(()), None) => Ok(()),
    }
}

async fn resolve_startup(
    agent: &Gents,
    tool_runtime: &ToolRuntimeContext,
    runtime_status: &RuntimeStatusHandle,
    prior_run: gents_protocol::startup_recovery::PriorRunObservation,
) -> Result<(
    Option<super::control_watcher::ControlSubscription>,
    gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot,
    gents_protocol::startup_recovery::StartupRecoveryReport,
)> {
    resolve_startup_until_with_prior(
        agent,
        tool_runtime,
        runtime_status,
        nuclei::time::Instant::now() + gents_tools::surface::PUBLICATION_WAIT,
        prior_run,
    )
    .await
}

async fn resolve_and_validate_startup_once(
    agent: &Gents,
    tool_runtime: &ToolRuntimeContext,
    deadline: nuclei::time::Instant,
) -> Result<gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot> {
    let mut resolved_snapshot = resolve_startup_snapshot(agent).await?;
    let publication = if snapshot::depends_on_publication(&resolved_snapshot) {
        let lease = match gents_tools::surface::publication_guard_until(
            tool_runtime.plugin_store_pin(),
            deadline,
        )
        .await
        {
            Ok(guard) => guard,
            Err(gents_pack::plugin::store::PublishedPluginReadError::Busy) => None,
            Err(gents_pack::plugin::store::PublishedPluginReadError::Absent(
                gents_pack::plugin::store::StoreAbsent::Missing,
            )) if tool_runtime
                .plugin_store_pin()
                .is_some_and(|pin| !pin.is_captured()) =>
            {
                None
            }
            Err(error) => return Err(error.into()),
        };
        // Re-resolve after the wait, held or not: a change committed while
        // startup waited must not wait for the watcher's own epoch.
        resolved_snapshot = resolve_startup_snapshot(agent).await?;
        lease
    } else {
        None
    };
    validate_startup_snapshot(agent, tool_runtime, &mut resolved_snapshot, deadline).await?;
    drop(publication);
    Ok(resolved_snapshot)
}

#[cfg(test)]
pub(super) async fn resolve_startup_until(
    agent: &Gents,
    tool_runtime: &ToolRuntimeContext,
    runtime_status: &RuntimeStatusHandle,
    deadline: nuclei::time::Instant,
) -> Result<(
    Option<super::control_watcher::ControlSubscription>,
    gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot,
    gents_protocol::startup_recovery::StartupRecoveryReport,
)> {
    let prior_run = match agent.prior_run_observation() {
        Some(observation) => observation,
        None => match crate::runtime::node_readiness_publisher::observe_prior_node_readiness(
            &agent.node,
            agent.node_did(),
        )
        .await
        {
            Ok(observation) => observation,
            Err(_) => gents_protocol::startup_recovery::PriorRunObservation::unknown(),
        },
    };
    resolve_startup_until_with_prior(agent, tool_runtime, runtime_status, deadline, prior_run).await
}

/// Startup's configuration, read under the plugin store's publication lease
/// when it selects plugins, waiting for an installer until `deadline`, and
/// the structured startup recovery report.
async fn resolve_startup_until_with_prior(
    agent: &Gents,
    tool_runtime: &ToolRuntimeContext,
    runtime_status: &RuntimeStatusHandle,
    deadline: nuclei::time::Instant,
    prior_run: gents_protocol::startup_recovery::PriorRunObservation,
) -> Result<(
    Option<super::control_watcher::ControlSubscription>,
    gents_automation::triggers::runtime_snapshot::ResolvedRuntimeSnapshot,
    gents_protocol::startup_recovery::StartupRecoveryReport,
)> {
    // Subscribe before reading startup configuration so racing commits remain pending.
    let control_subscription = match agent
        .document_runtime_context()
        .map(|_| super::control_watcher::subscribe_control_changes(&agent.node))
        .transpose()
    {
        Ok(subscription) => subscription,
        Err(error) => {
            runtime_status.publish_error(&format!("{error:#}")).await;
            return Err(error);
        }
    };
    let snapshot_started = std::time::Instant::now();
    let publication_wait = deadline.saturating_duration_since(nuclei::time::Instant::now());
    let mut attempt_deadline = deadline;
    let mut attempt = 0u32;
    let resolved_snapshot = loop {
        match resolve_and_validate_startup_once(agent, tool_runtime, attempt_deadline).await {
            Ok(snapshot) => break snapshot,
            Err(error)
                if gents_store::config_client::is_transient_store_failure_in(error.as_ref()) =>
            {
                let delay = agent.retry_policy.delay_for_attempt(attempt);
                tracing::warn!(
                    attempt = attempt + 1,
                    delay_ms = delay.as_millis() as u64,
                    error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
                    "transient store failure during startup snapshot resolution; retrying"
                );
                runtime_status.publish_error(&format!("{error:#}")).await;
                attempt = attempt.saturating_add(1);
                nuclei::time::sleep(delay).await;
                attempt_deadline = nuclei::time::Instant::now() + publication_wait;
            }
            Err(error) => {
                runtime_status.publish_error(&format!("{error:#}")).await;
                return Err(error);
            }
        }
    };
    tracing::info!(
        stage = "snapshot_resolve",
        attempts = attempt + 1,
        runnable_agents = resolved_snapshot.agents.len(),
        unavailable_agents = resolved_snapshot.unavailable_agents.len(),
        elapsed_ms = u64::try_from(snapshot_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "agent startup stage completed"
    );
    if resolved_snapshot
        .unavailable_agents
        .values()
        .any(|unavailable| unavailable.publication_busy)
    {
        runtime_status.request_publication_recovery();
    }
    let recovery_started = std::time::Instant::now();
    let recovery_identities = collect_recovery_identities(
        resolved_snapshot
            .agents
            .values()
            .map(|agent| &agent.agent_identity),
        resolved_snapshot
            .unavailable_agents
            .values()
            .map(|unavailable| unavailable.watcher_identity.as_ref().map(|id| &id.0)),
    );
    let recovery_report = run_and_record_recovery(
        &agent.node,
        agent.node_did(),
        agent.default_agent_did(),
        &recovery_identities,
        &agent.background_execution_registry,
        prior_run,
        agent.plugins().home(),
    )
    .await;
    tracing::info!(
        stage = "startup_recovery",
        recovered_total = recovery_report.counts.total_recovered(),
        recovery_errors = recovery_report.errors.len(),
        elapsed_ms = u64::try_from(recovery_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "agent startup stage completed"
    );
    agent.record_startup_recovery(recovery_report.clone());
    for (agent_did, reason) in &agent.unavailable_agents {
        tracing::warn!(
            agent_did = %agent_did,
            public_reason = ?reason.public_reason,
            diagnostic = %reason.diagnostic,
            "agent_config unavailable at startup"
        );
    }
    Ok((control_subscription, resolved_snapshot, recovery_report))
}

async fn sweep_scratch_on_startup(node: &Arc<defra_node::Node>, home: &std::path::Path) {
    let home_dir = home.to_path_buf();
    let opened = nuclei::task::spawn_blocking(move || {
        if !home_dir
            .join(gents_store::local::home::SCRATCH_DIR_NAME)
            .is_dir()
        {
            return Ok(None);
        }
        let root = gents_store::local::scratch::ScratchRoot::open(&home_dir)?;
        let current_pid = std::process::id();
        let _ = root.release_exited(|holder| {
            let Some(pid) = gents_store::local::scratch::parse_runtime_holder_pid(holder) else {
                return false;
            };
            if pid == current_pid {
                return false;
            }
            #[cfg(unix)]
            {
                let pid_i32 = i32::try_from(pid).unwrap_or(-1);
                if pid_i32 <= 0 {
                    return true;
                }
                let rc = unsafe { libc::kill(pid_i32, 0) };
                rc != 0 && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
            }
            #[cfg(not(unix))]
            {
                let _ = pid;
                false
            }
        });
        root.request_all()?;
        Ok::<_, gents_store::local::scratch::ScratchError>(Some(root))
    })
    .await;
    let root = match opened {
        Ok(Some(root)) => root,
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(%error, "could not prepare scratch directory for startup sweep");
            return;
        }
    };
    let Some(node_did) = node.node_identity_did().and_then(|did| did.parse().ok()) else {
        return;
    };
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), node_did);
    match root
        .sweep_owned(|class, key| {
            let access = access.clone();
            async move {
                match class {
                    gents_store::local::scratch::ScratchClass::Source => {
                        use gents_protocol::document_query::{
                            fields::source_workspace, Query, Selection,
                        };
                        let query = Query::<source_workspace::Doc>::select(Selection::doc_id())
                            .doc_id(key)
                            .render();
                        match access.read_for_decision(&query).await {
                            // A visible workspace is positively live so its
                            // abandoned `attempts/` build dirs are cleared
                            // while keeping `sealed/`. An empty ACP read cannot
                            // distinguish deletion from a workspace owned by
                            // another household node or not yet replicated, so
                            // fail safe to `Unknown` rather than deleting
                            // `sealed/`.
                            Ok(response) => match response
                                .pointer("/data/SourceWorkspace")
                                .and_then(serde_json::Value::as_array)
                            {
                                Some(rows) if !rows.is_empty() => {
                                    gents_store::local::scratch::OwnerLiveness::Live
                                }
                                Some(_) | None => {
                                    gents_store::local::scratch::OwnerLiveness::Unknown
                                }
                            },
                            Err(_) => gents_store::local::scratch::OwnerLiveness::Unknown,
                        }
                    }
                    gents_store::local::scratch::ScratchClass::Preview => {
                        gents_store::local::scratch::OwnerLiveness::Unknown
                    }
                }
            }
        })
        .await
    {
        Ok(report) => {
            let removed = report
                .passes
                .iter()
                .filter(|pass| pass.disposition == gents_store::local::scratch::Disposition::Remove)
                .count();
            let cleared = report
                .passes
                .iter()
                .filter(|pass| {
                    pass.disposition == gents_store::local::scratch::Disposition::ClearTmp
                })
                .count();
            if removed > 0 || cleared > 0 {
                tracing::info!(
                    removed,
                    cleared,
                    "swept stale scratch directories on startup"
                );
            }
        }
        Err(error) => {
            tracing::warn!(%error, "scratch startup sweep encountered an error");
        }
    }
}

fn collect_recovery_identities<'a, T>(
    runnable: impl Iterator<Item = &'a T>,
    unavailable: impl Iterator<Item = Option<&'a T>>,
) -> Vec<T>
where
    T: Clone + 'a,
{
    runnable
        .cloned()
        .chain(unavailable.flatten().cloned())
        .collect()
}

async fn run_recovery_mode_owned(
    agent: &Gents,
    external_shutdown: &mut watch::Receiver<bool>,
    lifecycle: &Arc<RuntimeLifecycleCoordinator>,
    prior_run: gents_protocol::startup_recovery::PriorRunObservation,
) -> Result<()> {
    tracing::warn!(
        node_did = %agent.node_did(),
        "starting runtime in fenced recovery mode; request admission, agents, triggers, cron, MCP, and pack services are disabled"
    );
    let identities = collect_recovery_identities(
        agent
            .agents()
            .iter()
            .map(|entry| &entry.agent.agent_identity),
        agent
            .unavailable_agents()
            .values()
            .map(|unavailable| unavailable.watcher_identity.as_ref().map(|id| &id.0)),
    );
    let recovery_started = std::time::Instant::now();
    if *external_shutdown.borrow() {
        return Ok(());
    }
    let recovery_report = nuclei::select! {
        biased;
        _ = external_shutdown.changed() => return Ok(()),
        report = async {
            let report = run_and_record_recovery(
                &agent.node,
                agent.node_did(),
                agent.default_agent_did(),
                &identities,
                &agent.background_execution_registry,
                prior_run,
                agent.plugins().home(),
            )
            .await;
            tracing::info!(
                stage = "startup_recovery",
                recovery_mode = true,
                recovered_total = report.counts.total_recovered(),
                recovery_errors = report.errors.len(),
                elapsed_ms = u64::try_from(recovery_started.elapsed().as_millis())
                    .unwrap_or(u64::MAX),
                "agent startup stage completed"
            );
            agent.record_startup_recovery(report.clone());
            if let Some(home) = agent.plugins().home() {
                sweep_scratch_on_startup(&agent.node, home).await;
            }
            let swept_pack_service_dirs = agent.plugins.sweep_stale_service_dirs().await;
            if swept_pack_service_dirs > 0 {
                tracing::info!(
                    swept = swept_pack_service_dirs,
                    "removed stale plugin service run directories during recovery startup"
                );
            }
            report
        } => report,
    };
    lifecycle
        .startup_recovered(recovery_report.stuck_or_failed())
        .await?;
    lifecycle.enter_recovery_mode().await?;

    let service_admission = agent.service_admission();
    if !*external_shutdown.borrow() {
        nuclei::select! {
            biased;
            _ = external_shutdown.changed() => {}
            _ = service_admission.retirement_requested() => {}
        }
    }
    Ok(())
}

async fn run_agent_owned(
    agent: Gents,
    mut external_shutdown: watch::Receiver<bool>,
    runtime_status: RuntimeStatusHandle,
    lifecycle: &Arc<RuntimeLifecycleCoordinator>,
    admission_gate: super::router::RuntimeAdmissionGate,
    prior_run: gents_protocol::startup_recovery::PriorRunObservation,
) -> Result<()> {
    let cancel = CancellationToken::new();
    let _cancel_on_drop = cancel.clone().drop_guard();
    let (fatal_error_tx, mut fatal_error_rx) = mpsc::unbounded_channel();
    let (runtime_shutdown_tx, shutdown) = watch::channel(false);
    runtime_status
        .set_reconcile_phase(ReconcilePhase::Resolving)
        .await;
    if agent.is_recovery_mode() {
        return run_recovery_mode_owned(&agent, &mut external_shutdown, lifecycle, prior_run).await;
    }
    let health_map = ServiceHealthMap::new();
    let tool_runtime = ToolRuntimeContext::new_with_node_did(
        agent.node.clone(),
        agent.mcp_pool.clone(),
        health_map.clone(),
        agent.local_hostname.clone(),
        agent.local_subnet.clone(),
        agent.node_did().to_string(),
        Some(agent.runtime_node_arc().identity.clone()),
    )
    .with_plugins(agent.plugins().clone())
    .with_tasks(Arc::new(gents_observe::triggers::task_run::TaskRuns))
    .with_registry_url(agent.registry_url().map(str::to_owned))
    .with_usage_cache(agent.usage_cache().clone())
    .with_native_executables(agent.native_executables().clone());
    let agent_startup_started = std::time::Instant::now();
    let backend_probe_started = std::time::Instant::now();
    registry::probe_and_promote_enabled_backends(&agent.node).await;
    tracing::info!(
        stage = "backend_probe",
        elapsed_ms = u64::try_from(backend_probe_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "agent startup stage completed"
    );

    let (control_subscription, resolved_snapshot, recovery_report) = nuclei::select! {
        biased;
        _ = external_shutdown.changed() => return Ok(()),
        resolved = resolve_startup(&agent, &tool_runtime, &runtime_status, prior_run) => resolved?,
    };
    // Sweep scratch directories only after `resolve_startup` has run startup
    // process recovery (reaping independently grouped child processes from any
    // crashed prior runtime) per `Scratch.lean`.
    if let Some(home) = agent.plugins().home() {
        sweep_scratch_on_startup(&agent.node, home).await;
    }
    lifecycle
        .startup_recovered(recovery_report.stuck_or_failed())
        .await?;
    let surface_failure_seed =
        SurfaceFailureLog::seeded_from(&resolved_snapshot.unavailable_agents);

    let startup_barrier = Arc::new(StartupBarrier::new(
        &resolved_snapshot
            .agents
            .values()
            .cloned()
            .collect::<Vec<_>>(),
    ));
    let admission_registry = AdmissionRegistry::new(agent.node.clone());
    let (enrollment_owner, enrollment_handle) =
        gents_p2p::p2p_reconcile::enrollment_authority_channel();
    *agent
        .enrollment_authority
        .write()
        .map_err(|_| anyhow::anyhow!("enrollment authority is unavailable"))? =
        Some(enrollment_handle.clone());
    let lsp_pool = tool_runtime.lsp_pool.clone();
    let control_tool_runtime = tool_runtime.clone();
    let runtime = tasks::runtime_context(
        &agent,
        tool_runtime,
        &admission_registry,
        &startup_barrier,
        &runtime_status,
        &enrollment_handle,
    );
    let runtime_for_runner = runtime.clone();
    let readiness_fatal_error = fatal_error_tx.clone();
    let slot_failure_policy: Arc<dyn crate::runtime::agent::reconcile::SlotFailurePolicy> =
        Arc::new(StartupSlotFailurePolicy {
            barrier: startup_barrier.clone(),
            runtime_status: runtime_status.clone(),
            admission_gate: admission_gate.clone(),
            runtime_cancel: cancel.clone(),
            fatal_error: fatal_error_tx,
            observer: agent.startup_build_failure_observer.clone(),
            budget: agent.startup_readiness.build_failure_budget,
        });
    let bootstrap_started = std::time::Instant::now();
    let generation_supervisor = GenerationSupervisor::bootstrap(
        resolved_snapshot,
        admission_registry.clone(),
        agent.retry_policy.clone(),
        move |agent, tool_surface, request_rx, capacity, generation, shutdown| {
            let runtime = runtime_for_runner.clone();
            async move {
                runtime
                    .run_agent(
                        agent,
                        tool_surface,
                        request_rx,
                        capacity,
                        generation,
                        shutdown,
                    )
                    .await
            }
        },
        runtime_status.clone(),
        shutdown.clone(),
        Some(slot_failure_policy),
    )
    .await?
    .with_observer(agent.runtime_snapshot_observer.clone());
    let initial_active_snapshot = generation_supervisor.current_snapshot();
    let placement_resolves = generation_supervisor.placement().resolve_requests();
    if let Err(error) = runtime_status
        .publish_startup_snapshot(initial_active_snapshot.as_ref())
        .await
    {
        drop(initial_active_snapshot);
        runtime_shutdown_tx.send_replace(true);
        cancel.cancel();
        let shutdown_result = generation_supervisor.shutdown_slots().await;
        return match shutdown_result {
            Ok(()) => Err(error).context("durably publish startup agent_config readiness source"),
            Err(shutdown_error) => Err(error).context(format!(
                "durably publish startup agent_config readiness source; agent_config slot shutdown also failed: {shutdown_error:#}"
            )),
        };
    }
    tracing::info!(
        stage = "supervisor_bootstrap",
        elapsed_ms = u64::try_from(bootstrap_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        total_elapsed_ms =
            u64::try_from(agent_startup_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        "agent startup stage completed"
    );
    // A snapshot's dispatchers hold its slots' request channels open, and a
    // retired slot exits only once they close: the watch takes the only
    // startup copy, so replacing it releases generation 1.
    let (active_snapshot_tx, active_snapshot_rx) = watch::channel(initial_active_snapshot);
    runtime.active_snapshots.bind(active_snapshot_rx.clone());
    runtime.job_driver.runtime().bind_snapshot(
        gents_automation::triggers::runtime_snapshot::ActiveSnapshotAgentIdentities::boxed(
            active_snapshot_rx.clone(),
        ),
    )?;
    let (reconcile_tx, reconcile_rx) = mpsc::channel(8);
    let _reconcile_tx_guard = reconcile_tx.clone();
    let (health_checker, backend_prober, backend_health_events_rx) =
        tasks::spawn_health_probes(&agent, &health_map, &admission_registry, &cancel);

    let swept_pack_service_dirs = agent.plugins.sweep_stale_service_dirs().await;
    if swept_pack_service_dirs > 0 {
        tracing::info!(
            swept = swept_pack_service_dirs,
            "removed stale plugin service run directories on startup"
        );
    }

    let startup_tasks = StartupTasks {
        agent: &agent,
        cancel: &cancel,
        shutdown: &shutdown,
        runtime_status: &runtime_status,
        active_snapshot_rx: &active_snapshot_rx,
        startup_barrier: &startup_barrier,
    };
    let runtime_snapshot_observer_handle = tasks::spawn_snapshot_observer(startup_tasks);
    let trigger_engine_handle = tasks::spawn_trigger_engine(startup_tasks);
    let callback_engine_handle = tasks::spawn_callback_engine(startup_tasks);
    let readiness_handle = tasks::spawn_readiness(startup_tasks, lifecycle, readiness_fatal_error);

    let mut background_tasks = JoinSet::new();

    tasks::spawn_node_tasks(
        startup_tasks,
        &mut background_tasks,
        &runtime,
        enrollment_owner,
        &enrollment_handle,
    );
    tasks::spawn_request_tasks(
        startup_tasks,
        &mut background_tasks,
        &admission_gate,
        lifecycle,
    );

    let reconcile_active_snapshot_tx = active_snapshot_tx.clone();
    let reconcile_shutdown = shutdown.clone();
    background_tasks.spawn(async move {
        BackgroundTaskResult::Reconcile(
            generation_supervisor
                .run(
                    reconcile_active_snapshot_tx,
                    reconcile_rx,
                    reconcile_shutdown,
                )
                .await,
        )
    });

    tasks::spawn_control_watcher(
        startup_tasks,
        &mut background_tasks,
        control_subscription,
        &reconcile_tx,
        control_tool_runtime,
        backend_health_events_rx,
        placement_resolves,
        surface_failure_seed,
    );

    let service_admission = agent.service_admission();
    let result = nuclei::select! {
        biased;
        Some(error) = fatal_error_rx.recv() => Err(error),
        _ = external_shutdown.changed() => Ok(()),
        _ = service_admission.retirement_requested() => Ok(()),
        Some(joined) = background_tasks.join_next() => match joined {
            Ok(task) => task.into_result(),
            Err(error) => Err(anyhow!("background task join failed: {error}")),
        },
        else => Ok(()),
    };
    if let Err(error) = &result {
        tracing::error!(
            error = %gents_protocol::error_chain::ErrorChain(error.as_ref()),
            "runtime stopping on this error; draining before exit"
        );
    }

    shutdown_runtime(
        result,
        &agent,
        lifecycle,
        &runtime_shutdown_tx,
        &cancel,
        OwnedRuntimeTasks {
            background_tasks,
            readiness_handle,
            trigger_engine_handle,
            callback_engine_handle,
            health_checker,
            backend_prober,
            runtime_snapshot_observer_handle,
            admission_registry,
        },
        lsp_pool,
    )
    .await
}

#[cfg(test)]
mod degraded_reason_tests;

#[cfg(test)]
mod startup_slot_failure_policy_tests;

#[cfg(test)]
mod surface_failure_log_tests;

#[cfg(test)]
mod lifecycle_coordinator_tests;
