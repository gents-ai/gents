/// Runs startup recovery and returns whether it found stuck work a
/// predecessor left, or could not tell because a recovery pass failed.
pub(super) async fn log_recovery(
    node: &std::sync::Arc<defra_node::Node>,
    node_did: &str,
    default_agent_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    executions: &gents_toolcalls::call::hook::background_executions::BackgroundExecutionRegistry,
) -> bool {
    // The inference-call sweep is parent-gated and must run after request repair.
    let outcome =
        crate::runtime::startup_recovery::run_startup_recovery_with_executions_and_identities(
            node, node_did, identities, executions,
        )
        .await;
    let mut recovered_any = false;
    let mut recovery_failed = false;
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
                recovery_failed = true;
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
            recovery_failed = true;
            tracing::warn!(%agent_did, %error, "session child relationship recovery failed");
        }
        if let Err(error) = gents_session::session::recover_agent_session_relationships_with_access(
            &access, node_did, &actor,
        )
        .await
        {
            recovery_failed = true;
            tracing::warn!(%agent_did, %error, "session relationship recovery failed");
        }
        if let Err(error) = gents_observe::triggers::engine::durable::recover_outcomes_with_access(
            &access, node_did, agent_did,
        )
        .await
        {
            recovery_failed = true;
            tracing::warn!(%agent_did, %error, "agent trigger outcome recovery failed");
        }
    }

    match outcome.tool_calls {
        Ok(report) => {
            if report.tool_calls_recovered > 0 {
                recovered_any = true;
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
            recovery_failed = true;
        }
    }

    match outcome.inference_calls {
        Ok(report) => {
            if report.calls_recovered > 0 {
                recovered_any = true;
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
            recovery_failed = true;
        }
    }

    match outcome.task_hooks {
        Ok(report) => {
            if report > 0 {
                recovered_any = true;
                tracing::info!(
                    node_did = %node_did,
                    records = report,
                    "recovering interrupted task hook cleanup"
                );
            }
        }
        Err(error) => {
            tracing::warn!(node_did = %node_did, error = %error, "startup task hook recovery failed");
            recovery_failed = true;
        }
    }

    match outcome.requests {
        Ok(report) => {
            if report.requests_recovered > 0 {
                recovered_any = true;
                tracing::info!(
                    node_did = %node_did,
                    count = report.requests_recovered,
                    "recovered stuck requests"
                );
            }
            if report.background_wakes_redriven > 0 {
                recovered_any = true;
                tracing::info!(
                    node_did = %node_did,
                    count = report.background_wakes_redriven,
                    "redrove failed background-completion wakes"
                );
            }
            if report.responses_recovered > 0 {
                recovered_any = true;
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
                recovery_failed = true;
                tracing::warn!(
                    node_did = %node_did,
                    count = report.signing_skipped,
                    "startup request recovery skipped agents without signing capability"
                );
            }
        }
        Err(error) => {
            tracing::warn!(node_did = %node_did, error = %error, "startup recovery failed");
            recovery_failed = true;
        }
    }

    if !recovered_any {
        tracing::debug!(
            node_did = %node_did,
            default_agent_did = %default_agent_did,
            "startup recovery found no stuck documents"
        );
    }
    recovered_any || recovery_failed
}
