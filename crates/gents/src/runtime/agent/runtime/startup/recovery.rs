use std::path::Path;
use std::sync::Arc;

use chrono::Utc;
use gents_protocol::startup_recovery::{
    write_startup_recovery_report, PriorRunObservation, StartupRecoveryLayerCounts,
    StartupRecoveryLayerError, StartupRecoveryReport,
};

/// Runs startup recovery, persists a structured [`StartupRecoveryReport`] on
/// every startup, and logs an operator warning iff the prior run ended
/// uncleanly, recovery repaired stuck work, or a recovery pass failed
/// (Lean `Recovery.CrashAwareness.decideStartupRecovery`).
pub(super) async fn run_and_record_recovery(
    node: &Arc<defra_node::Node>,
    node_did: &str,
    default_agent_did: &str,
    identities: &[Arc<dyn gents_store::identity::NodeIdentity>],
    executions: &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
    prior_run: PriorRunObservation,
    home_dir: Option<&Path>,
) -> StartupRecoveryReport {
    let recovery_started = std::time::Instant::now();
    // The inference-call sweep is parent-gated and must run after request repair.
    let sweeps_started = std::time::Instant::now();
    let outcome =
        crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
            node, node_did, identities, executions,
        )
        .await;
    let sweeps_elapsed_ms = u64::try_from(sweeps_started.elapsed().as_millis()).unwrap_or(u64::MAX);

    let per_agent_started = std::time::Instant::now();
    let mut counts = StartupRecoveryLayerCounts::default();
    let mut errors = Vec::new();
    for identity in identities {
        let agent_did = identity.did();
        let resolved = (|| {
            let actor = identity::Did::new(agent_did)?;
            let access = gents_store::config_client::ConfigAccess::local_managed_agent(
                node.clone(),
                actor.clone(),
                identity.as_ref(),
            )?;
            Ok::<_, anyhow::Error>((actor, access))
        })();
        let (actor, access) = match resolved {
            Ok(resolved) => resolved,
            Err(error) => {
                tracing::warn!(%agent_did, error = %format!("{error:#}"), "agent recovery signing capability unavailable");
                errors.push(StartupRecoveryLayerError {
                    layer: "agent_signing".to_owned(),
                    agent_did: Some(agent_did.to_owned()),
                    error: format!("{error:#}"),
                });
                continue;
            }
        };
        match gents_store::config_client::session_children::recover_agent_session_child_relationships_with_access(
            &access, node_did, &actor,
        )
        .await
        {
            Ok(repaired) => {
                counts.session_children_repaired += repaired;
                if repaired > 0 {
                    tracing::info!(%agent_did, count = repaired, "repaired agent session child relationships");
                }
            }
            Err(error) => {
                tracing::warn!(%agent_did, error = %format!("{error:#}"), "session child relationship recovery failed");
                errors.push(StartupRecoveryLayerError {
                    layer: "session_children".to_owned(),
                    agent_did: Some(agent_did.to_owned()),
                    error: format!("{error:#}"),
                });
            }
        }
        match gents_session::session::recover_agent_session_relationships_with_access(
            &access, node_did, &actor,
        )
        .await
        {
            Ok(repaired) => {
                counts.session_relationships_repaired += repaired;
                if repaired > 0 {
                    tracing::info!(%agent_did, count = repaired, "repaired agent session relationships");
                }
            }
            Err(error) => {
                tracing::warn!(%agent_did, error = %format!("{error:#}"), "session relationship recovery failed");
                errors.push(StartupRecoveryLayerError {
                    layer: "session_relationships".to_owned(),
                    agent_did: Some(agent_did.to_owned()),
                    error: format!("{error:#}"),
                });
            }
        }
        match gents_observe::triggers::engine::durable::recover_outcomes_with_access(
            &access, node_did, agent_did,
        )
        .await
        {
            Ok(repaired) => {
                counts.trigger_outcomes_repaired += repaired;
                if repaired > 0 {
                    tracing::info!(%agent_did, count = repaired, "recovered agent trigger outcomes");
                }
            }
            Err(error) => {
                tracing::warn!(%agent_did, error = %format!("{error:#}"), "agent trigger outcome recovery failed");
                errors.push(StartupRecoveryLayerError {
                    layer: "trigger_outcomes".to_owned(),
                    agent_did: Some(agent_did.to_owned()),
                    error: format!("{error:#}"),
                });
            }
        }
    }

    let per_agent_elapsed_ms =
        u64::try_from(per_agent_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let report = build_recovery_report(node_did, outcome, prior_run, counts, errors);
    tracing::info!(
        stage = "recovery_breakdown",
        node_did = %node_did,
        agents = identities.len(),
        sweeps_elapsed_ms,
        per_agent_elapsed_ms,
        total_elapsed_ms =
            u64::try_from(recovery_started.elapsed().as_millis()).unwrap_or(u64::MAX),
        recovered_total = report.counts.total_recovered(),
        recovery_errors = report.errors.len(),
        "startup recovery breakdown completed"
    );
    let decision = report.decision();

    if decision.emit_notice {
        tracing::warn!(
            node_did = %node_did,
            default_agent_did = %default_agent_did,
            previous_exit = report.previous_exit.as_str(),
            recovered_total = report.counts.total_recovered(),
            recovery_errors = report.errors.len(),
            summary = %report.summary,
            "startup recovery detected unclean exit or repaired stuck work"
        );
    } else {
        tracing::debug!(
            node_did = %node_did,
            default_agent_did = %default_agent_did,
            previous_exit = report.previous_exit.as_str(),
            "startup recovery found no stuck documents after clean prior state"
        );
    }

    if decision.persist_report {
        if let Some(home_dir) = home_dir {
            let persist_home = home_dir.to_path_buf();
            let persist_report = report.clone();
            let write_result = nuclei::task::spawn_blocking(move || {
                write_startup_recovery_report(&persist_home, &persist_report)
            })
            .await;
            if let Err(error) = write_result {
                tracing::warn!(
                    node_did = %node_did,
                    home = %home_dir.display(),
                    error = %error,
                    "failed to persist startup recovery report"
                );
            }
        }
    }

    report
}

fn build_recovery_report(
    node_did: &str,
    outcome: crate::runtime::startup_recovery::StartupRecoveryOutcome,
    prior_run: PriorRunObservation,
    mut counts: StartupRecoveryLayerCounts,
    mut errors: Vec<StartupRecoveryLayerError>,
) -> StartupRecoveryReport {
    match outcome.tool_calls {
        Ok(report) => {
            counts.tool_calls_recovered = report.tool_calls_recovered;
            if report.tool_calls_recovered > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.tool_calls_recovered,
                    "recovered stuck tool calls"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                error = %format!("{error:#}"),
                "startup tool-call recovery failed"
            );
            errors.push(StartupRecoveryLayerError {
                layer: "tool_calls".to_owned(),
                agent_did: None,
                error: format!("{error:#}"),
            });
        }
    }

    match outcome.inference_calls {
        Ok(report) => {
            counts.inference_calls_recovered = report.calls_recovered;
            if report.calls_recovered > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.calls_recovered,
                    "recovered stale inference calls"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                error = %format!("{error:#}"),
                "startup inference-call recovery failed"
            );
            errors.push(StartupRecoveryLayerError {
                layer: "inference_calls".to_owned(),
                agent_did: None,
                error: format!("{error:#}"),
            });
        }
    }

    match outcome.task_hooks {
        Ok(report) => {
            counts.task_hooks_recovered = report;
            if report > 0 {
                tracing::info!(
                    node_did = %node_did,
                    records = report,
                    "recovering interrupted task hook cleanup"
                );
            }
        }
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                error = %format!("{error:#}"),
                "startup task hook recovery failed"
            );
            errors.push(StartupRecoveryLayerError {
                layer: "task_hooks".to_owned(),
                agent_did: None,
                error: format!("{error:#}"),
            });
        }
    }

    match outcome.requests {
        Ok(report) => {
            counts.requests_recovered = report.requests_recovered;
            counts.requests_awaiting_outcome = report.requests_awaiting_outcome;
            counts.background_wakes_redriven = report.background_wakes_redriven;
            counts.responses_recovered = report.responses_recovered;
            if report.requests_recovered > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.requests_recovered,
                    "recovered stuck requests"
                );
            }
            if report.background_wakes_redriven > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.background_wakes_redriven,
                    "redrove failed background-completion wakes"
                );
            }
            if report.responses_recovered > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.responses_recovered,
                    "recovered stuck responses"
                );
            }
            if report.requests_awaiting_outcome > 0 {
                tracing::info!(
                    node_did = %node_did,
                    count = report.requests_awaiting_outcome,
                    "startup recovery left requests awaiting outcome"
                );
            }
            if report.requests_failed > 0 {
                tracing::warn!(
                    node_did = %node_did,
                    count = report.requests_failed,
                    "startup request recovery failed to repair stuck requests"
                );
                errors.push(StartupRecoveryLayerError {
                    layer: "requests".to_owned(),
                    agent_did: None,
                    error: format!("{} request(s) failed recovery", report.requests_failed),
                });
            }
            if report.background_wakes_failed > 0 {
                tracing::warn!(
                    node_did = %node_did,
                    count = report.background_wakes_failed,
                    "startup background-wake recovery failed to redrive wakes"
                );
                errors.push(StartupRecoveryLayerError {
                    layer: "background_wakes".to_owned(),
                    agent_did: None,
                    error: format!(
                        "{} background wake(s) failed redrive",
                        report.background_wakes_failed
                    ),
                });
            }
            if let Some(wake_error) = report.background_wake_error {
                tracing::warn!(
                    node_did = %node_did,
                    error = %wake_error,
                    "startup background-wake recovery failed"
                );
                errors.push(StartupRecoveryLayerError {
                    layer: "background_wakes".to_owned(),
                    agent_did: None,
                    error: wake_error,
                });
            }
            let recorded_signing_errors = errors
                .iter()
                .filter(|error| error.layer == "agent_signing")
                .count();
            if report.signing_skipped > recorded_signing_errors {
                tracing::warn!(
                    node_did = %node_did,
                    count = report.signing_skipped,
                    "startup request recovery skipped agents without signing capability"
                );
                errors.push(StartupRecoveryLayerError {
                    layer: "requests_signing".to_owned(),
                    agent_did: None,
                    error: format!(
                        "{} agent(s) skipped due to unavailable signing capability",
                        report.signing_skipped
                    ),
                });
            }
        }
        Err(error) => {
            tracing::warn!(
                node_did = %node_did,
                error = %format!("{error:#}"),
                "startup recovery failed"
            );
            errors.push(StartupRecoveryLayerError {
                layer: "requests".to_owned(),
                agent_did: None,
                error: format!("{error:#}"),
            });
        }
    }

    let previous_run_unclean = prior_run.exit.is_unclean();
    let recovered_any = counts.total_recovered() > 0;
    let recovery_failed = !errors.is_empty();
    let summary = StartupRecoveryReport::format_summary(
        prior_run.exit,
        prior_run.process_state,
        &counts,
        &errors,
    );

    StartupRecoveryReport {
        node_did: node_did.to_owned(),
        recorded_at: Utc::now().to_rfc3339(),
        previous_exit: prior_run.exit,
        previous_process_state: prior_run.process_state,
        previous_run_unclean,
        recovered_any,
        recovery_failed,
        counts,
        errors,
        summary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProcessLifecycleState;
    use gents_inference::admission::InferenceCallRecoveryReport;
    use gents_protocol::node_readiness::{NodeReadinessProcessState, ProcessAction};
    use gents_protocol::startup_recovery::{read_startup_recovery_report, PreviousRunExit};
    use gents_session::request::lifecycle::RecoveryReport;
    use gents_toolcalls::call::lifecycle::ToolCallRecoveryReport;

    fn clean_outcome() -> crate::runtime::startup_recovery::StartupRecoveryOutcome {
        crate::runtime::startup_recovery::StartupRecoveryOutcome {
            tool_calls: Ok(ToolCallRecoveryReport::default()),
            requests: Ok(RecoveryReport::default()),
            inference_calls: Ok(InferenceCallRecoveryReport::default()),
            task_hooks: Ok(0),
        }
    }

    #[test]
    fn summarizes_all_four_repaired_and_failed_combinations() {
        let neither = build_recovery_report(
            "did:node",
            clean_outcome(),
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(!neither.recovered_any);
        assert!(!neither.recovery_failed);
        assert!(!neither.stuck_or_failed());

        let mut repaired_only_input = clean_outcome();
        repaired_only_input.requests = Ok(RecoveryReport {
            requests_recovered: 2,
            ..Default::default()
        });
        let repaired_only = build_recovery_report(
            "did:node",
            repaired_only_input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(repaired_only.recovered_any);
        assert!(!repaired_only.recovery_failed);
        assert!(repaired_only.stuck_or_failed());

        let mut failed_only_input = clean_outcome();
        failed_only_input.tool_calls = Err(anyhow::anyhow!("tool-call sweep failed"));
        let failed_only = build_recovery_report(
            "did:node",
            failed_only_input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(!failed_only.recovered_any);
        assert!(failed_only.recovery_failed);
        assert!(failed_only.stuck_or_failed());

        let mut both_input = clean_outcome();
        both_input.task_hooks = Ok(1);
        both_input.inference_calls = Err(anyhow::anyhow!("inference sweep failed"));
        let both = build_recovery_report(
            "did:node",
            both_input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(both.recovered_any);
        assert!(both.recovery_failed);
        assert!(both.stuck_or_failed());
    }

    #[test]
    fn signing_skips_and_per_agent_failures_mark_failed_without_marking_repaired() {
        let mut signing_skip_input = clean_outcome();
        signing_skip_input.requests = Ok(RecoveryReport {
            signing_skipped: 1,
            ..Default::default()
        });
        let signing_skip = build_recovery_report(
            "did:node",
            signing_skip_input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(!signing_skip.recovered_any);
        assert!(signing_skip.recovery_failed);
        assert!(signing_skip.stuck_or_failed());

        let per_agent = build_recovery_report(
            "did:node",
            clean_outcome(),
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            vec![StartupRecoveryLayerError {
                layer: "agent_signing".to_owned(),
                agent_did: Some("did:agent".to_owned()),
                error: "missing signing capability".to_owned(),
            }],
        );
        assert!(!per_agent.recovered_any);
        assert!(per_agent.recovery_failed);
        assert!(per_agent.stuck_or_failed());
    }

    #[test]
    fn unexpired_leases_alone_do_not_mark_repaired_or_failed() {
        let mut awaiting_input = clean_outcome();
        awaiting_input.requests = Ok(RecoveryReport {
            requests_awaiting_outcome: 3,
            ..Default::default()
        });
        let report = build_recovery_report(
            "did:node",
            awaiting_input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(!report.recovered_any);
        assert!(!report.recovery_failed);
        assert!(!report.stuck_or_failed());
        assert_eq!(report.counts.requests_awaiting_outcome, 3);
    }

    #[test]
    fn failed_request_and_wake_rows_mark_recovery_failed() {
        let mut input = clean_outcome();
        input.requests = Ok(RecoveryReport {
            requests_failed: 1,
            background_wakes_failed: 2,
            ..Default::default()
        });
        let report = build_recovery_report(
            "did:node",
            input,
            PriorRunObservation::first_start(),
            StartupRecoveryLayerCounts::default(),
            Vec::new(),
        );
        assert!(!report.recovered_any);
        assert!(report.recovery_failed);
        assert!(report.should_notify());
        assert_eq!(report.errors.len(), 2);
    }

    async fn setup_recovery_store() -> (
        gents_store::test_support::TestStore,
        Arc<dyn gents_store::identity::NodeIdentity>,
        gents_store::config_client::ConfigAccess,
    ) {
        let db = crate::support::trial_store("startup-recovery-crash-awareness").await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "startup-recovery-user").await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, _user, owner_access) = signed_home.into_parts();
        let agent_identity =
            gents_store::identity::resolve_agent_identity(db.node_identity.as_ref(), &binding)
                .unwrap();
        (db, agent_identity, owner_access)
    }

    #[nuclei::test]
    async fn clean_shutdown_restart_persists_report_and_emits_no_notice() {
        let (db, agent_identity, _owner_access) = setup_recovery_store().await;
        let node = db.node.clone();
        let node_did = db.node_identity.did().to_owned();
        let home = tempfile::tempdir().unwrap();

        let (owner, status) = crate::runtime::status::RuntimeStatusHandle::start(
            node.clone(),
            node_did.clone(),
            crate::runtime::storage_fault::StorageFaultObservation::new(),
        );
        status
            .initialize_startup(agent_identity.did())
            .await
            .unwrap();
        status
            .set_process_state_durable(ProcessLifecycleState::Ready)
            .await
            .unwrap();
        status
            .apply_process_action(ProcessAction::BeginShutdown, false, false)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            status
                .apply_process_action(ProcessAction::FinishShutdown, false, true)
                .await
                .unwrap(),
            Ok(NodeReadinessProcessState::Shutdown)
        );
        owner.close().await.unwrap();
        drop(status);

        let prior = crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
            .await
            .unwrap();
        assert_eq!(prior.exit, PreviousRunExit::CleanShutdown);
        assert_eq!(
            prior.process_state,
            Some(NodeReadinessProcessState::Shutdown)
        );

        let executions =
            gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default();
        let report = run_and_record_recovery(
            &node,
            &node_did,
            agent_identity.did(),
            std::slice::from_ref(&agent_identity),
            &executions,
            prior,
            Some(home.path()),
        )
        .await;

        assert!(!report.previous_run_unclean);
        assert!(!report.recovered_any);
        assert!(!report.recovery_failed, "errors: {:?}", report.errors);
        assert!(!report.should_notify());

        let persisted = read_startup_recovery_report(home.path())
            .unwrap()
            .expect("startup recovery report must be persisted on clean startup");
        assert_eq!(persisted, report);

        node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn unclean_prior_ready_state_persists_report_and_records_unclean_exit() {
        let (db, agent_identity, _owner_access) = setup_recovery_store().await;
        let node = db.node.clone();
        let node_did = db.node_identity.did().to_owned();
        let home = tempfile::tempdir().unwrap();

        let (owner, status) = crate::runtime::status::RuntimeStatusHandle::start(
            node.clone(),
            node_did.clone(),
            crate::runtime::storage_fault::StorageFaultObservation::new(),
        );
        status
            .initialize_startup(agent_identity.did())
            .await
            .unwrap();
        status
            .set_process_state_durable(ProcessLifecycleState::Ready)
            .await
            .unwrap();
        // Simulate SIGKILL: drop without BeginShutdown/FinishShutdown.
        owner.close().await.unwrap();
        drop(status);

        let prior = crate::runtime::startup_readiness::claim_startup_readiness(&node, &node_did)
            .await
            .unwrap();
        assert_eq!(prior.exit, PreviousRunExit::Unclean);
        assert_eq!(prior.process_state, Some(NodeReadinessProcessState::Ready));

        let executions =
            gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default();
        let report = run_and_record_recovery(
            &node,
            &node_did,
            agent_identity.did(),
            std::slice::from_ref(&agent_identity),
            &executions,
            prior,
            Some(home.path()),
        )
        .await;

        assert!(report.previous_run_unclean);
        assert!(!report.recovery_failed, "errors: {:?}", report.errors);
        assert!(report.should_notify());

        let persisted = read_startup_recovery_report(home.path())
            .unwrap()
            .expect("startup recovery report must be persisted on unclean startup");
        assert_eq!(persisted, report);

        let bad_agent: Arc<dyn gents_store::identity::NodeIdentity> =
            Arc::new(gents_store::identity::KeyIdentity::generate().unwrap());
        let failed = run_and_record_recovery(
            &node,
            &node_did,
            agent_identity.did(),
            &[agent_identity.clone(), bad_agent],
            &executions,
            prior,
            Some(home.path()),
        )
        .await;
        assert!(failed.recovery_failed);
        assert!(failed.should_notify());

        let persisted_failed = read_startup_recovery_report(home.path())
            .unwrap()
            .expect("failed startup recovery report must be persisted");
        assert_eq!(persisted_failed, failed);

        node.shutdown().await.unwrap();
    }

    #[nuclei::test]
    async fn per_agent_sweep_error_marks_recovery_failed_and_records_error() {
        let (db, _valid_agent, _owner_access) = setup_recovery_store().await;
        let node = db.node.clone();
        let node_did = db.node_identity.did().to_owned();
        let home = tempfile::tempdir().unwrap();

        let bad_agent: Arc<dyn gents_store::identity::NodeIdentity> =
            Arc::new(gents_store::identity::KeyIdentity::generate().unwrap());
        let executions =
            gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry::default();
        let report = run_and_record_recovery(
            &node,
            &node_did,
            bad_agent.did(),
            std::slice::from_ref(&bad_agent),
            &executions,
            PriorRunObservation::first_start(),
            Some(home.path()),
        )
        .await;

        assert!(!report.previous_run_unclean);
        assert!(report.recovery_failed);
        assert!(report.should_notify());
        assert!(
            report
                .errors
                .iter()
                .any(|error| error.agent_did.as_deref() == Some(bad_agent.did())),
            "expected per-agent error in {:?}",
            report.errors
        );

        let persisted = read_startup_recovery_report(home.path())
            .unwrap()
            .expect("startup recovery report must be persisted even on failure");
        assert_eq!(persisted, report);

        node.shutdown().await.unwrap();
    }
}
