/// Summary of a startup recovery pass, distinguishing repaired stuck work from
/// recovery failures so callers and logs never conflate the two.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(in super::super) struct StartupRecoveryOutcome {
    pub repaired: bool,
    pub failed: bool,
}

impl StartupRecoveryOutcome {
    /// Returns whether the runtime should enter its recovery transition
    /// (preserving `StartupContext.hasStuckRequests` semantics).
    pub(in super::super) fn needs_recovery_transition(self) -> bool {
        self.repaired || self.failed
    }
}

/// Runs startup recovery and returns whether it repaired stuck work left by a
/// predecessor and/or encountered any recovery failures.
pub(super) async fn log_recovery(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    default_agent_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    executions: &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
) -> StartupRecoveryOutcome {
    // The inference-call sweep is parent-gated and must run after request repair.
    let outcome =
        crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
            node, node_did, identities, executions,
        )
        .await;
    let mut per_agent_failed = false;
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
                per_agent_failed = true;
                tracing::warn!(%agent_did, %error, "agent recovery signing capability unavailable");
                continue;
            }
        };
        if let Err(error) =
            gents_store::config_client::session_children::recover_agent_session_child_relationships_with_access(
                &access, node_did, &actor,
            )
            .await
        {
            per_agent_failed = true;
            tracing::warn!(%agent_did, %error, "session child relationship recovery failed");
        }
        if let Err(error) = gents_session::session::recover_agent_session_relationships_with_access(
            &access, node_did, &actor,
        )
        .await
        {
            per_agent_failed = true;
            tracing::warn!(%agent_did, %error, "session relationship recovery failed");
        }
        if let Err(error) = gents_observe::triggers::engine::durable::recover_outcomes_with_access(
            &access, node_did, agent_did,
        )
        .await
        {
            per_agent_failed = true;
            tracing::warn!(%agent_did, %error, "agent trigger outcome recovery failed");
        }
    }

    summarize_recovery_outcome(node_did, default_agent_did, outcome, per_agent_failed)
}

fn summarize_recovery_outcome(
    node_did: &str,
    default_agent_did: &str,
    outcome: crate::runtime::startup_recovery::StartupRecoveryOutcome,
    per_agent_failed: bool,
) -> StartupRecoveryOutcome {
    let mut repaired = false;
    let mut failed = per_agent_failed;

    match outcome.tool_calls {
        Ok(report) => {
            if report.tool_calls_recovered > 0 {
                repaired = true;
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
                error = %error,
                "startup tool-call recovery failed"
            );
            failed = true;
        }
    }

    match outcome.inference_calls {
        Ok(report) => {
            if report.calls_recovered > 0 {
                repaired = true;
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
                error = %error,
                "startup inference-call recovery failed"
            );
            failed = true;
        }
    }

    match outcome.task_hooks {
        Ok(report) => {
            if report > 0 {
                repaired = true;
                tracing::info!(
                    node_did = %node_did,
                    records = report,
                    "recovering interrupted task hook cleanup"
                );
            }
        }
        Err(error) => {
            tracing::warn!(node_did = %node_did, error = %error, "startup task hook recovery failed");
            failed = true;
        }
    }

    match outcome.requests {
        Ok(report) => {
            if report.requests_recovered > 0 {
                repaired = true;
                tracing::info!(
                    node_did = %node_did,
                    count = report.requests_recovered,
                    "recovered stuck requests"
                );
            }
            if report.background_wakes_redriven > 0 {
                repaired = true;
                tracing::info!(
                    node_did = %node_did,
                    count = report.background_wakes_redriven,
                    "redrove failed background-completion wakes"
                );
            }
            if report.responses_recovered > 0 {
                repaired = true;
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
                    "startup recovery deferred requests with unexpired leases"
                );
            }
            if report.signing_skipped > 0 {
                failed = true;
                tracing::warn!(
                    node_did = %node_did,
                    count = report.signing_skipped,
                    "startup request recovery skipped agents without signing capability"
                );
            }
        }
        Err(error) => {
            tracing::warn!(node_did = %node_did, error = %error, "startup recovery failed");
            failed = true;
        }
    }

    if !repaired && !failed {
        tracing::debug!(
            node_did = %node_did,
            default_agent_did = %default_agent_did,
            "startup recovery found no stuck documents"
        );
    } else if failed {
        tracing::warn!(
            node_did = %node_did,
            default_agent_did = %default_agent_did,
            repaired,
            "startup recovery completed with failures"
        );
    }

    StartupRecoveryOutcome { repaired, failed }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_inference::admission::InferenceCallRecoveryReport;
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
        let neither = summarize_recovery_outcome("did:node", "did:agent", clean_outcome(), false);
        assert_eq!(
            neither,
            StartupRecoveryOutcome {
                repaired: false,
                failed: false,
            }
        );
        assert!(!neither.needs_recovery_transition());

        let mut repaired_only_input = clean_outcome();
        repaired_only_input.requests = Ok(RecoveryReport {
            requests_recovered: 2,
            ..Default::default()
        });
        let repaired_only =
            summarize_recovery_outcome("did:node", "did:agent", repaired_only_input, false);
        assert_eq!(
            repaired_only,
            StartupRecoveryOutcome {
                repaired: true,
                failed: false,
            }
        );
        assert!(repaired_only.needs_recovery_transition());

        let mut failed_only_input = clean_outcome();
        failed_only_input.tool_calls = Err(anyhow::anyhow!("tool-call sweep failed"));
        let failed_only =
            summarize_recovery_outcome("did:node", "did:agent", failed_only_input, false);
        assert_eq!(
            failed_only,
            StartupRecoveryOutcome {
                repaired: false,
                failed: true,
            }
        );
        assert!(failed_only.needs_recovery_transition());

        let mut both_input = clean_outcome();
        both_input.task_hooks = Ok(1);
        both_input.inference_calls = Err(anyhow::anyhow!("inference sweep failed"));
        let both = summarize_recovery_outcome("did:node", "did:agent", both_input, false);
        assert_eq!(
            both,
            StartupRecoveryOutcome {
                repaired: true,
                failed: true,
            }
        );
        assert!(both.needs_recovery_transition());
    }

    #[test]
    fn signing_skips_and_per_agent_failures_mark_failed_without_marking_repaired() {
        let mut signing_skip_input = clean_outcome();
        signing_skip_input.requests = Ok(RecoveryReport {
            signing_skipped: 1,
            ..Default::default()
        });
        let signing_skip =
            summarize_recovery_outcome("did:node", "did:agent", signing_skip_input, false);
        assert_eq!(
            signing_skip,
            StartupRecoveryOutcome {
                repaired: false,
                failed: true,
            }
        );
        assert!(signing_skip.needs_recovery_transition());

        let per_agent = summarize_recovery_outcome("did:node", "did:agent", clean_outcome(), true);
        assert_eq!(
            per_agent,
            StartupRecoveryOutcome {
                repaired: false,
                failed: true,
            }
        );
        assert!(per_agent.needs_recovery_transition());
    }

    #[test]
    fn unexpired_leases_alone_do_not_mark_repaired_or_failed() {
        let mut awaiting_input = clean_outcome();
        awaiting_input.requests = Ok(RecoveryReport {
            requests_awaiting_outcome: 3,
            ..Default::default()
        });
        let outcome = summarize_recovery_outcome("did:node", "did:agent", awaiting_input, false);
        assert_eq!(
            outcome,
            StartupRecoveryOutcome {
                repaired: false,
                failed: false,
            }
        );
        assert!(!outcome.needs_recovery_transition());
    }
}
