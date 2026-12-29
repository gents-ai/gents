use std::path::PathBuf;
use std::sync::Arc;

use nuclei::sync::CancellationToken;
use nuclei::sync::{mpsc, watch};
use nuclei::task::JoinSet;

use super::super::context::{RuntimeContext, StartupBarrier};
use super::lifecycle_coordinator::RuntimeLifecycleCoordinator;
use super::BackgroundTaskResult;
use crate::runtime::agent::Gents;
use crate::runtime::status::RuntimeStatusHandle;
use gents_automation::triggers::runtime_snapshot::{
    ActiveRuntimeSnapshot, ResolvedRuntimeSnapshot,
};
use gents_inference::admission::AdmissionRegistry;
use gents_p2p::p2p_reconcile::{EnrollmentAuthorityHandle, EnrollmentAuthorityOwner};
use gents_session::mcp::health::{spawn_health_checker, HealthCheckerRuntime, ServiceHealthMap};
use gents_tools::surface::ToolRuntimeContext;

#[derive(Clone, Copy)]
pub(super) struct StartupTasks<'a> {
    pub(super) agent: &'a Gents,
    pub(super) cancel: &'a CancellationToken,
    pub(super) shutdown: &'a watch::Receiver<bool>,
    pub(super) runtime_status: &'a RuntimeStatusHandle,
    pub(super) active_snapshot_rx: &'a watch::Receiver<Arc<ActiveRuntimeSnapshot>>,
    pub(super) startup_barrier: &'a Arc<StartupBarrier>,
}

pub(super) fn runtime_context(
    agent: &Gents,
    tool_runtime: ToolRuntimeContext,
    admission_registry: &AdmissionRegistry,
    startup_barrier: &Arc<StartupBarrier>,
    runtime_status: &RuntimeStatusHandle,
    enrollment_handle: &EnrollmentAuthorityHandle,
) -> RuntimeContext {
    let job_driver = gents_toolcalls::background::job::driver::JobDriver::with_service_admission(
        gents_toolcalls::background::job::driver::JobRuntime {
            node: agent.node.clone(),
            agent_snapshots: Default::default(),
            plugins: agent.plugins().clone(),
            home: agent
                .plugins()
                .home()
                .map(std::path::Path::to_path_buf)
                .unwrap_or_default(),
            tool_root: agent.operator_tool_root().map(PathBuf::from),
            session_goals: Arc::new(gents_observe::goal::session_message::SessionGoals),
        },
        agent.service_admission(),
    );
    let runtime = RuntimeContext {
        node: agent.node.clone(),
        tool_runtime,
        admission_registry: admission_registry.clone(),
        backend_health: agent.backend_health.clone(),
        hook_failure_policy: agent.hook_failure_policy,
        rendered_request_capture_factory: agent.rendered_request_capture_factory.clone(),
        rendered_request_pin_cache: Arc::default(),
        background_execution_registry: agent.background_execution_registry.clone(),
        inference_observations: agent.inference_observations.clone(),
        startup_barrier: startup_barrier.clone(),
        startup_readiness: agent.startup_readiness.clone(),
        runtime_status: runtime_status.clone(),
        operator_tool_root: agent.operator_tool_root().map(PathBuf::from),
        sandbox_denied_paths: agent.sandbox_denied_paths().to_vec(),
        job_driver,
        enrollment_authority: enrollment_handle.clone(),
        active_snapshots: Default::default(),
    };
    runtime
}

pub(super) fn spawn_health_probes(
    agent: &Gents,
    health_map: &ServiceHealthMap,
    admission: &gents_inference::admission::AdmissionRegistry,
    cancel: &CancellationToken,
) -> (
    nuclei::Task<()>,
    nuclei::Task<()>,
    nuclei::sync::mpsc::Receiver<()>,
) {
    let health_checker = spawn_health_checker(
        HealthCheckerRuntime {
            node: agent.node.clone(),
            node_did: agent.node_did().to_string(),
            mcp_pool: agent.mcp_pool.clone(),
            health_map: health_map.clone(),
            local_hostname: agent.local_hostname.clone(),
            local_subnet: agent.local_subnet.clone(),
            options: agent.health_checker_options.clone(),
        },
        cancel.child_token(),
    );
    let (backend_health_events_tx, backend_health_events_rx) = nuclei::sync::mpsc::channel::<()>(1);
    let backend_prober = gents_inference::backends::health::spawn_backend_prober(
        agent.node.clone(),
        agent.backend_health.clone(),
        agent.backend_prober_options.clone(),
        backend_health_events_tx,
        cancel.child_token(),
        agent.node_did().to_string(),
        std::sync::Arc::new(admission.clone()),
    );
    (health_checker, backend_prober, backend_health_events_rx)
}

pub(super) fn spawn_snapshot_observer(startup: StartupTasks<'_>) -> Option<nuclei::Task<()>> {
    let StartupTasks {
        agent,
        shutdown,
        active_snapshot_rx,
        ..
    } = startup;
    let runtime_snapshot_observer_handle =
        if let Some(observer) = agent.runtime_snapshot_observer.clone() {
            let mut snapshot_rx = active_snapshot_rx.clone();
            let mut observer_shutdown = shutdown.clone();
            Some(nuclei::spawn(async move {
                loop {
                    let (generation, fingerprint, runnable) = {
                        let snapshot = snapshot_rx.borrow_and_update();
                        let mut ids: Vec<String> = snapshot.agents.keys().cloned().collect();
                        ids.sort();
                        (
                            snapshot.generation,
                            snapshot.configuration_fingerprint(),
                            ids,
                        )
                    };
                    observer.on_generation_published(generation, &fingerprint, &runnable);

                    nuclei::select! {
                        changed = snapshot_rx.changed() => {
                            if changed.is_err() {
                                break;
                            }
                        }
                        _ = observer_shutdown.changed() => break,
                    }
                }
            }))
        } else {
            None
        };
    runtime_snapshot_observer_handle
}

pub(super) fn spawn_trigger_engine(startup: StartupTasks<'_>) -> nuclei::Task<()> {
    let StartupTasks {
        agent,
        cancel,
        runtime_status,
        active_snapshot_rx,
        startup_barrier,
        ..
    } = startup;
    let trigger_engine_node = agent.node.clone();
    let trigger_engine_schedule_snapshot_rx = active_snapshot_rx.clone();
    let trigger_engine_event_snapshot_rx = active_snapshot_rx.clone();
    let trigger_engine_goal_snapshot_rx = active_snapshot_rx.clone();
    let trigger_engine_manual_snapshot_rx = active_snapshot_rx.clone();
    let trigger_engine_materializer_snapshot_rx = active_snapshot_rx.clone();
    let trigger_engine_cancel = cancel.child_token();
    let trigger_engine_startup_barrier = startup_barrier.clone();
    let trigger_engine_node_did = agent.node_did().to_string();
    let trigger_engine_runtime_observer = agent.runtime_snapshot_observer.clone();
    let trigger_engine_runtime_status = runtime_status.clone();
    let trigger_engine_allows_commands = agent
        .document_runtime_context()
        .is_some_and(|context| context.tool_ceiling.permits_bash_write());
    let trigger_engine_tool_root = agent
        .document_runtime_context()
        .and_then(|context| context.tool_ceiling.root())
        .map(std::path::Path::to_path_buf);
    let trigger_engine_handle = nuclei::spawn(async move {
        nuclei::select! {
            _ = trigger_engine_cancel.cancelled() => return,
            _ = trigger_engine_startup_barrier.wait_ready() => {}
        }
        let recovery_identities = trigger_engine_materializer_snapshot_rx
            .borrow()
            .watcher_identities();
        let workspace_recovery = match recovery_identities {
            Ok(identities) => gents_automation::triggers::engine::production_materializer::recover_workspace_binding_pending_requests(
                &trigger_engine_node, &trigger_engine_node_did, &identities,
            ).await,
            Err(error) => Err(error),
        };
        match workspace_recovery {
            Ok(recovered) if recovered > 0 => {
                tracing::info!(recovered, "recovered workspace-binding-pending requests")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "workspace binding recovery sweep failed"),
        }
        match gents_automation::triggers::engine::manual_command_source::recover_orphaned_command_task_runs(
            &trigger_engine_node,
            &trigger_engine_node_did,
        )
        .await
        {
            Ok(recovered) if recovered > 0 => {
                tracing::info!(recovered, "interrupted orphaned CommandTaskRun rows on boot")
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "CommandTaskRun boot recovery sweep failed"),
        }
        let schedule_source: Box<dyn gents_automation::triggers::engine::TriggerSource> = Box::new(
            gents_automation::triggers::engine::schedule_source::ScheduleSource::new(
                trigger_engine_schedule_snapshot_rx,
                trigger_engine_node.clone(),
                trigger_engine_cancel.clone(),
            ),
        );
        let event_source: Box<dyn gents_automation::triggers::engine::TriggerSource> = Box::new(
            gents_automation::triggers::engine::event_source::EventSource::new(
                trigger_engine_event_snapshot_rx,
                trigger_engine_node.clone(),
                trigger_engine_cancel.clone(),
            )
            .with_runtime_observer(trigger_engine_runtime_observer),
        );
        let goal_source: Box<dyn gents_automation::triggers::engine::TriggerSource> = Box::new(
            gents_automation::triggers::engine::goal_source::GoalSource::new(
                trigger_engine_goal_snapshot_rx,
                trigger_engine_node.clone(),
                trigger_engine_cancel.clone(),
            )
            .with_runtime_status(trigger_engine_runtime_status),
        );
        let manual_command_source: Box<dyn gents_automation::triggers::engine::TriggerSource> =
            Box::new(
                gents_automation::triggers::engine::manual_command_source::ManualCommandSource::new(
                    trigger_engine_manual_snapshot_rx,
                    trigger_engine_node.clone(),
                    trigger_engine_cancel.clone(),
                ),
            );
        let sources: Vec<Box<dyn gents_automation::triggers::engine::TriggerSource>> = vec![
            schedule_source,
            event_source,
            goal_source,
            manual_command_source,
        ];
        gents_automation::triggers::engine::run_trigger_engine(
            trigger_engine_node,
            trigger_engine_materializer_snapshot_rx,
            sources,
            trigger_engine_tool_root,
            trigger_engine_allows_commands,
            trigger_engine_cancel,
        )
        .await;
    });
    trigger_engine_handle
}

pub(super) fn spawn_callback_engine(startup: StartupTasks<'_>) -> nuclei::Task<()> {
    let StartupTasks {
        agent,
        cancel,
        active_snapshot_rx,
        startup_barrier,
        ..
    } = startup;
    let callback_node = agent.node.clone();
    let callback_node_did = agent.node_did().to_string();
    let callback_ceiling = agent
        .document_runtime_context()
        .and_then(|context| context.tool_ceiling.root())
        .map(std::path::Path::to_path_buf);
    let callback_plugins = agent.plugins().clone();
    let callback_cancel = cancel.child_token();
    let callback_snapshots = active_snapshot_rx.clone();
    let callback_startup_barrier = startup_barrier.clone();
    let callback_engine_handle = nuclei::spawn(async move {
        nuclei::select! {
            _ = callback_cancel.cancelled() => return,
            _ = callback_startup_barrier.wait_ready() => {}
        }
        if let Err(error) = gents_automation::triggers::callback::run_callback_engine(
            callback_node,
            callback_node_did,
            callback_ceiling,
            callback_plugins,
            callback_snapshots,
            callback_cancel,
        )
        .await
        {
            tracing::error!(%error, "callback engine exited");
        }
    });
    callback_engine_handle
}

pub(super) fn spawn_readiness(
    startup: StartupTasks<'_>,
    lifecycle: &Arc<RuntimeLifecycleCoordinator>,
    readiness_fatal_error: mpsc::UnboundedSender<anyhow::Error>,
) -> nuclei::Task<()> {
    let StartupTasks {
        cancel,
        runtime_status,
        startup_barrier,
        active_snapshot_rx,
        ..
    } = startup;
    let (ready_agent_count, ready_unavailable_count) = {
        let initial = active_snapshot_rx.borrow();
        (initial.agents.len(), initial.unavailable_agents.len())
    };
    let ready_cancel = cancel.child_token();
    let ready_startup_barrier = startup_barrier.clone();
    let ready_lifecycle = lifecycle.clone();
    let ready_runtime_status = runtime_status.clone();
    let readiness_handle = nuclei::spawn(async move {
        let mut watchdog = nuclei::time::interval(std::time::Duration::from_secs(60));
        watchdog.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Delay);
        watchdog.tick().await;
        loop {
            nuclei::select! {
                _ = ready_cancel.cancelled() => return,
                _ = ready_startup_barrier.wait_ready() => break,
                _ = watchdog.tick() => {
                    let pending = ready_startup_barrier.pending_agents().await;
                    tracing::warn!(
                        pending_agents = ?pending,
                        "startup readiness barrier is still waiting; a build may be wedged"
                    );
                }
            }
        }
        let became_ready = match ready_lifecycle.become_ready().await {
            Ok(ready) => ready,
            Err(error) => {
                tracing::error!(error = %error, "failed to durably publish runtime readiness");
                let _ = readiness_fatal_error
                    .send(error.context("durably publish runtime Ready state"));
                return;
            }
        };
        if !became_ready {
            return;
        }
        let demoted = ready_runtime_status.readiness().observation();
        let demoted = demoted.demotions();
        if demoted.is_empty() {
            tracing::info!(
                runnable_agents = ready_agent_count,
                unavailable_agents = ready_unavailable_count,
                "gents ready"
            );
        } else {
            let mut demoted_ids: Vec<&String> = demoted.keys().collect();
            demoted_ids.sort();
            tracing::warn!(
                runnable_agents = ready_agent_count.saturating_sub(demoted.len()),
                unavailable_agents = ready_unavailable_count + demoted.len(),
                demoted_agents = ?demoted_ids,
                "gents ready (degraded: startup build failures demoted agents)"
            );
        }
    });
    readiness_handle
}

pub(super) fn spawn_node_tasks(
    startup: StartupTasks<'_>,
    background_tasks: &mut JoinSet<BackgroundTaskResult>,
    runtime: &RuntimeContext,
    enrollment_owner: EnrollmentAuthorityOwner,
    enrollment_handle: &EnrollmentAuthorityHandle,
) {
    let StartupTasks {
        agent,
        cancel,
        active_snapshot_rx,
        ..
    } = startup;
    let completion_node = agent.node.clone();
    let completion_node_did = agent.node_did().to_string();
    let completion_background_executions = agent.background_execution_registry.clone();
    let completion_job_driver = runtime.job_driver.clone();
    let completion_agents =
        gents_automation::triggers::runtime_snapshot::ActiveSnapshotAgentIdentities::boxed(
            active_snapshot_rx.clone(),
        );
    let completion_cancel = cancel.child_token();
    background_tasks.spawn(async move {
        BackgroundTaskResult::BackgroundCompletion(
            crate::runtime::background_completion_observer::run_background_completion_observer(
                completion_node,
                completion_node_did,
                completion_background_executions,
                completion_job_driver,
                completion_agents,
                completion_cancel,
            )
            .await,
        )
    });

    let indexer_node = agent.node.clone();
    let indexer_node_did = agent.node_did().to_string();
    let indexer_agents =
        gents_automation::triggers::runtime_snapshot::ActiveSnapshotAgentIdentities::boxed(
            active_snapshot_rx.clone(),
        );
    let indexer_cancel = cancel.child_token();
    background_tasks.spawn(async move {
        BackgroundTaskResult::SessionSearchIndexer(
            crate::runtime::session_search_indexer::run_session_search_indexer(
                indexer_node,
                indexer_node_did,
                indexer_agents,
                indexer_cancel,
            )
            .await,
        )
    });

    let enrollment_node = agent.node.clone();
    let enrollment_identity = agent.runtime_node_arc().identity.clone();
    let enrollment_cancel = cancel.child_token();
    let enrollment_intervals = agent.p2p_intervals;
    background_tasks.spawn(async move {
        BackgroundTaskResult::EnrollmentReconcile(
            gents_p2p::p2p_reconcile::run_enrollment_reconciler(
                enrollment_node,
                enrollment_identity,
                enrollment_owner,
                enrollment_intervals,
                enrollment_cancel,
            )
            .await,
        )
    });

    let pairing_node = agent.node.clone();
    let pairing_identity = agent.runtime_node_arc().identity.clone();
    let pairing_enrollment = enrollment_handle.clone();
    let pairing_cancel = cancel.child_token();
    let pairing_intervals = agent.p2p_intervals;
    background_tasks.spawn(async move {
        BackgroundTaskResult::PairingReconcile(
            gents_p2p::p2p_reconcile::run_pairing_reconciler(
                pairing_node,
                pairing_identity,
                pairing_enrollment,
                pairing_intervals,
                pairing_cancel,
            )
            .await,
        )
    });

    let registry_node = agent.node.clone();
    let registry_node_did = agent.node_did().to_string();
    let registry_cancel = cancel.child_token();
    let registry_network_id = agent.p2p_network_id.clone();
    let registry_intervals = agent.p2p_intervals;
    let registry_enrollment = enrollment_handle.clone();
    let registry_identity = agent.runtime_node_arc().identity.clone();
    background_tasks.spawn(async move {
        BackgroundTaskResult::RegistryHeartbeat(
            gents_p2p::p2p_reconcile::run_registry_heartbeat(
                registry_node,
                registry_node_did,
                registry_network_id,
                registry_intervals,
                Some(registry_enrollment),
                Some(registry_identity),
                registry_cancel,
            )
            .await,
        )
    });

    let endpoint_node = agent.node.clone();
    let endpoint_identity = agent.runtime_node_arc().identity.clone();
    let endpoint_cancel = cancel.child_token();
    let endpoint_intervals = agent.p2p_intervals;
    let endpoint_enrollment = enrollment_handle.clone();
    let advertised_graphql_url = agent.advertised_graphql_url.clone();
    background_tasks.spawn(async move {
        BackgroundTaskResult::EndpointHeartbeat(
            gents_p2p::p2p_reconcile::run_endpoint_heartbeat(
                endpoint_node,
                endpoint_identity,
                advertised_graphql_url,
                endpoint_intervals,
                Some(endpoint_enrollment),
                endpoint_cancel,
            )
            .await,
        )
    });

    let session_command_node = agent.node.clone();
    let session_command_identity = agent.runtime_node_arc().identity.clone();
    let session_command_agents = active_snapshot_rx.clone();
    let session_command_cancel = cancel.child_token();
    let session_command_sweep = agent.p2p_intervals.pairing_sweep;
    background_tasks.spawn(async move {
        BackgroundTaskResult::SessionCommandReconcile(
            crate::runtime::agent::session_commands::run_session_command_reconciler_with_agents(
                session_command_node,
                session_command_identity,
                Some(session_command_agents),
                session_command_sweep,
                session_command_cancel,
            )
            .await,
        )
    });

    if let Some(plugin_home) = agent.plugins().home().map(std::path::Path::to_path_buf) {
        let actors_node = agent.node.clone();
        let actors_cancel = cancel.child_token();
        let services_plugins = Arc::clone(agent.plugins());
        let services_cancel = cancel.child_token();
        background_tasks.spawn(async move {
            gents_pack::actor::run_pack_actor_supervisor(actors_node, plugin_home, actors_cancel)
                .await;
            BackgroundTaskResult::PackActors(Ok(()))
        });
        background_tasks.spawn(async move {
            run_pack_service_reconciler(services_plugins, services_cancel).await;
            BackgroundTaskResult::PackServices(Ok(()))
        });
    }
}

const PACK_SERVICE_RECONCILE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(2);

async fn run_pack_service_reconciler(
    plugins: Arc<gents_plugin_exec::executor::PluginExecutor>,
    cancel: CancellationToken,
) {
    let mut ticker = nuclei::time::interval(PACK_SERVICE_RECONCILE_INTERVAL);
    ticker.set_missed_tick_behavior(nuclei::time::MissedTickBehavior::Skip);
    loop {
        nuclei::select! {
            () = cancel.cancelled() => break,
            _ = ticker.tick() => {
                if !plugins.has_tracked_services() {
                    continue;
                }
                let Some(pin) = plugins.store_pin().cloned() else {
                    continue;
                };
                let observed_before_seq = plugins.service_seq();
                let listed = nuclei::task::spawn_blocking(move || {
                    let guard = pin.try_shared()?;
                    gents_pack::plugin::store::list_records(guard.home())
                        .map_err(gents_pack::plugin::store::PublishedPluginReadError::Read)
                })
                .join()
                .await;
                match listed {
                    Ok(Ok(records)) => {
                        let retired = plugins.reconcile_services(&records, observed_before_seq).await;
                        if retired > 0 {
                            tracing::info!(retired, "retired obsolete pack-owned native services");
                        }
                    }
                    Ok(Err(gents_pack::plugin::store::PublishedPluginReadError::Absent(_))) => {
                        let retired = plugins.reconcile_services(&[], observed_before_seq).await;
                        if retired > 0 {
                            tracing::info!(
                                retired,
                                "retired pack-owned native services after plugin store became absent"
                            );
                        }
                    }
                    Ok(Err(gents_pack::plugin::store::PublishedPluginReadError::Busy)) => {}
                    Ok(Err(error)) => {
                        tracing::warn!(%error, "pack service reconciler deferred on store observation");
                    }
                    Err(error) => {
                        tracing::warn!(%error, "pack service reconciler task failed");
                    }
                }
            }
        }
    }
}

pub(super) fn spawn_request_tasks(
    startup: StartupTasks<'_>,
    background_tasks: &mut JoinSet<BackgroundTaskResult>,
    admission_gate: &super::super::router::RuntimeAdmissionGate,
    lifecycle: &Arc<RuntimeLifecycleCoordinator>,
) {
    let StartupTasks {
        agent,
        cancel,
        shutdown,
        runtime_status,
        active_snapshot_rx,
        ..
    } = startup;
    let control_node = agent.node.clone();
    let control_node_did = agent.node_did().to_owned();
    let control_executions = agent.background_execution_registry.clone();
    let control_agents =
        gents_automation::triggers::runtime_snapshot::ActiveSnapshotAgentIdentities::boxed(
            active_snapshot_rx.clone(),
        );
    let control_cancel = cancel.child_token();
    let control_sweep = agent.p2p_intervals.pairing_sweep;
    background_tasks.spawn(async move {
        BackgroundTaskResult::ToolControlReconcile(
            gents_toolcalls::call::control::client::run(
                control_node,
                control_node_did,
                control_executions,
                control_agents,
                control_sweep,
                control_cancel,
            )
            .await,
        )
    });

    let directory_node = agent.node.clone();
    let directory_source_did = agent.node_did().to_string();
    let directory_cancel = cancel.child_token();
    let directory_intervals = agent.p2p_intervals;
    background_tasks.spawn(async move {
        BackgroundTaskResult::DirectoryProjection(
            gents_p2p::directory_projection::run_directory_projection(
                directory_node,
                directory_source_did,
                directory_intervals,
                directory_cancel,
            )
            .await,
        )
    });

    let router_node = agent.node.clone();
    let router_node_did = agent.node_did().to_string();
    let router_active_snapshot_rx = active_snapshot_rx.clone();
    let router_shutdown = shutdown.clone();
    let router_admission_gate = admission_gate.clone();
    let router_runtime_status = runtime_status.clone();
    let router_runtime_snapshot_observer = agent.runtime_snapshot_observer.clone();
    let router_backend_health = agent.backend_health.clone();
    #[cfg(test)]
    let mut router_stopped = agent.router_stopped_probe.clone();
    let supervised_shutdown = router_shutdown.clone();
    let supervised_lifecycle = lifecycle.clone();
    let supervised_failures = router_runtime_status.clone();
    #[cfg(test)]
    let router_restart_policy = agent
        .router_restart_policy
        .unwrap_or(super::super::router::supervision::ROUTER_RESTART_POLICY);
    #[cfg(not(test))]
    let router_restart_policy = super::super::router::supervision::ROUTER_RESTART_POLICY;
    background_tasks.spawn(async move {
        BackgroundTaskResult::Router(
            super::super::router::supervision::supervise_router(
                move |serving| {
                    super::super::router::run_router(super::super::router::RouterConfig {
                        node: router_node.clone(),
                        node_did: router_node_did.clone(),
                        active_snapshot_rx: router_active_snapshot_rx.clone(),
                        shutdown: router_shutdown.clone(),
                        admission_gate: router_admission_gate.clone(),
                        runtime_status: router_runtime_status.clone(),
                        runtime_snapshot_observer: router_runtime_snapshot_observer.clone(),
                        backend_health: router_backend_health.clone(),
                        serving,
                        #[cfg(test)]
                        router_stopped: router_stopped.take(),
                    })
                },
                supervised_shutdown,
                move || {
                    let lifecycle = supervised_lifecycle.clone();
                    async move { lifecycle.reopen_admission_for_router_restart().await }
                },
                move |summary: String| {
                    let status = supervised_failures.clone();
                    async move { status.publish_router_failed(&summary).await }
                },
                router_restart_policy,
            )
            .await,
        )
    });

    let executor_status_active_snapshot_rx = active_snapshot_rx.clone();
    let executor_status_runtime_status = runtime_status.clone();
    let executor_status_shutdown = shutdown.clone();
    background_tasks.spawn(async move {
        BackgroundTaskResult::ExecutorStatus(
            crate::runtime::status::run_executor_status_observer(
                executor_status_active_snapshot_rx,
                executor_status_runtime_status,
                executor_status_shutdown,
            )
            .await,
        )
    });
}

#[expect(
    clippy::too_many_arguments,
    reason = "each argument is a different owner's hand-off (task set, subscription, reconcile channel, tool runtime, two signals, failure seed); a bundle would hide which owner supplies which one"
)]
pub(super) fn spawn_control_watcher(
    startup: StartupTasks<'_>,
    background_tasks: &mut JoinSet<BackgroundTaskResult>,
    control_subscription: Option<super::super::control_watcher::ControlSubscription>,
    reconcile_tx: &mpsc::Sender<ResolvedRuntimeSnapshot>,
    control_tool_runtime: ToolRuntimeContext,
    backend_health_events_rx: nuclei::sync::mpsc::Receiver<()>,
    placement_resolves: nuclei::sync::watch::Receiver<u64>,
    surface_failures: super::surface_failure_log::SurfaceFailureLog,
) {
    let StartupTasks {
        agent,
        shutdown,
        runtime_status,
        ..
    } = startup;
    if agent.document_runtime_context().is_some() {
        let control_node = agent.node.clone();
        let control_subscription =
            control_subscription.expect("document runtime context has control subscription");
        let control_node_did = agent.node_did().to_string();
        let control_context = agent
            .document_runtime_context()
            .cloned()
            .expect("checked document runtime context");
        let control_tx = reconcile_tx.clone();
        let control_backend_admission = agent.backend_admission.clone();
        let control_system_log = agent.system_log;
        let control_runtime_status = runtime_status.clone();
        let control_shutdown = shutdown.clone();
        background_tasks.spawn(async move {
            BackgroundTaskResult::Control(
                super::super::control_watcher::run_control_watcher(
                    super::super::control_watcher::ControlWatcherInputs {
                        node: control_node,
                        backend_admission: control_backend_admission,
                        subscription: control_subscription,
                        node_did: control_node_did,
                        resolve_context: control_context,
                        tool_runtime: control_tool_runtime,
                        system_log: control_system_log,
                        proposals_tx: control_tx,
                        runtime_status: control_runtime_status,
                        health_events_rx: backend_health_events_rx,
                        placement_resolves,
                        shutdown: control_shutdown,
                        surface_failures,
                    },
                )
                .await,
            )
        });
    }
}
