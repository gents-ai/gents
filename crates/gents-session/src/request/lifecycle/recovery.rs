use super::*;
use anyhow::Context;
use gents_protocol::row::AgentRequestRow;

#[path = "canonical_recovery.rs"]
mod canonical_recovery;

pub(super) use canonical_recovery::request_segments;

#[cfg(any(test, feature = "test-fixtures"))]
pub use canonical_recovery::{
    recover_expired_generation_with_access_for_test, RecoveryFacts, RecoveryResult,
    RecoverySelectionChoice, RecoverySelectionRejected,
};

#[derive(Debug, Default)]
struct ActiveRequestRecoveryReport {
    requests: TerminalRepairReport,
    responses_recovered: usize,
    signing_skipped: usize,
}

impl RequestLifecycle {
    pub async fn recover_all_with_identities(
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    ) -> Result<RecoveryReport> {
        Self::recover_all_with_identities_at(node, node_did, identities, chrono::Utc::now()).await
    }

    /// [`Self::recover_all_with_identities`] judging lease expiry at `now`.
    pub async fn recover_all_with_identities_at(
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<RecoveryReport> {
        let active = recover_active_requests_at(node, node_did, identities, now).await?;
        let (background_wakes_redriven, background_wakes_failed, background_wake_error) =
            match Self::redrive_failed_background_wakeups_with_identities(
                node, node_did, identities,
            )
            .await
            {
                Ok(wakes) => (wakes.redriven, wakes.failed, None),
                Err(error) => (0, 0, Some(format!("{error:#}"))),
            };
        Ok(RecoveryReport {
            responses_recovered: active.responses_recovered,
            requests_recovered: active.requests.repaired,
            requests_failed: active.requests.failed,
            requests_awaiting_outcome: active.requests.awaiting_outcome,
            background_wakes_redriven,
            background_wakes_failed,
            background_wake_error,
            signing_skipped: active.signing_skipped,
        })
    }

    pub async fn repair_terminal_requests_with_identities(
        node: &std::sync::Arc<EmbeddedNode>,
        node_did: &str,
        identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    ) -> Result<TerminalRepairReport> {
        Ok(
            recover_active_requests_at(node, node_did, identities, chrono::Utc::now())
                .await?
                .requests,
        )
    }
}

async fn recover_active_requests_at(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
    now: chrono::DateTime<chrono::Utc>,
) -> Result<ActiveRequestRecoveryReport> {
    let (accesses, signing_skipped) =
        configured_agent_accesses_with_skips(node, node_did, identities)?;
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for (actor, access) in &accesses {
        let query = {
            use gents_protocol::document_query::{
                fields::agent_request as fields, Filter, Query, Selection,
            };
            Query::select(
                Selection::doc_id()
                    .field(fields::REQUEST_ID)
                    .field(fields::LIFECYCLE_STATE)
                    .field(fields::NODE_DID)
                    .field(fields::REQUESTER_DID)
                    .field(fields::AGENT_DID)
                    .field(fields::SESSION_ID)
                    .field(fields::INTERRUPT_GENERATION)
                    .field(fields::EXECUTION_GENERATION)
                    .field(fields::EXECUTION_LEASE_EXPIRES_AT),
            )
            .filter(Filter::eq(fields::NODE_DID, node_did))
            .filter(Filter::eq(fields::AGENT_DID, actor))
            .filter(Filter::any_of(
                fields::LIFECYCLE_STATE,
                [
                    RequestLifecycleState::Claimed,
                    RequestLifecycleState::Processing,
                    RequestLifecycleState::ResumingBackend,
                ]
                .into_iter()
                .map(RequestLifecycleState::as_str),
            ))
            .render()
        };
        let response = access.read(&query).await?;
        let agent_rows: Vec<AgentRequestRow> =
            serde_json::from_value(response["data"]["AgentRequest"].clone())
                .context("decoding active requests for recovery")?;
        for row in agent_rows {
            let doc_id = row
                .doc_id
                .as_ref()
                .context("active AgentRequest is missing _docID")?;
            if seen.insert(doc_id.clone()) {
                rows.push(row);
            }
        }
    }
    let mut report = ActiveRequestRecoveryReport {
        requests: TerminalRepairReport {
            scanned: rows.len(),
            ..Default::default()
        },
        signing_skipped,
        ..Default::default()
    };

    for row in &rows {
        let request_doc_id = match row.doc_id.as_deref() {
            Some(value) => value,
            None => {
                report.requests.failed += 1;
                tracing::warn!(
                    request_id = %row.request_id,
                    "active AgentRequest is missing _docID"
                );
                continue;
            }
        };
        let session_id = match row.session_id.as_deref() {
            Some(value) => value,
            None => {
                report.requests.failed += 1;
                tracing::warn!(
                    request_doc_id,
                    request_id = %row.request_id,
                    "active AgentRequest is missing session_id"
                );
                continue;
            }
        };

        let Some(expected_generation) = row
            .execution_generation
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        else {
            report.requests.failed += 1;
            tracing::warn!(
                request_doc_id,
                request_id = %row.request_id,
                "active AgentRequest is missing execution_generation"
            );
            continue;
        };
        let Some(expected_expiry) = row
            .execution_lease_expires_at
            .as_deref()
            .filter(|value| !value.trim().is_empty())
        else {
            report.requests.failed += 1;
            tracing::warn!(
                request_doc_id,
                request_id = %row.request_id,
                execution_generation = expected_generation,
                "active AgentRequest is missing execution_lease_expires_at"
            );
            continue;
        };
        let expiry = match chrono::DateTime::parse_from_rfc3339(expected_expiry) {
            Ok(value) => value.with_timezone(&chrono::Utc),
            Err(error) => {
                report.requests.failed += 1;
                tracing::warn!(
                    request_doc_id,
                    request_id = %row.request_id,
                    execution_generation = expected_generation,
                    execution_lease_expires_at = expected_expiry,
                    error = %error,
                    "active AgentRequest has malformed execution_lease_expires_at"
                );
                continue;
            }
        };
        if expiry > now {
            report.requests.awaiting_outcome += 1;
            continue;
        }

        let agent_did = row
            .agent_did
            .as_deref()
            .context("request is missing agent DID")?;
        let access = accesses
            .get(agent_did)
            .context("request agent signer unavailable")?;
        if row.lifecycle_state == Some(RequestLifecycleState::ResumingBackend) {
            match super::backend_wait::repark_expired_resume(
                access,
                request_doc_id,
                expected_generation,
                expected_expiry,
            )
            .await
            {
                Ok(true) => report.requests.repaired += 1,
                Ok(false) => report.requests.awaiting_outcome += 1,
                Err(error) => {
                    report.requests.failed += 1;
                    tracing::warn!(request_doc_id, %error, "could not return expired resumed request to backend wait");
                }
            }
            continue;
        }

        match canonical_recovery::recover_expired_generation_at(
            access,
            row,
            expected_generation,
            expected_expiry,
            now,
        )
        .await
        {
            Ok(canonical_recovery::RecoveryResult::Won { published }) => {
                report.requests.repaired += 1;
                report.responses_recovered += published;
            }
            Ok(canonical_recovery::RecoveryResult::Lost) => {
                report.requests.awaiting_outcome += 1;
            }
            Err(error) if definitive_output_corruption(&error) => {
                // Failed recovery rolled back. Revoke only the same observed
                // lease tuple; a renewal/recovery winner makes this lose. This
                // metadata-only escape never repairs or chooses payload twins.
                match super::execution_lease::revoke_execution_preserving_output_with_access(
                    access,
                    row,
                    super::RequestTerminalOutcome::Dead,
                    &format!("canonical output integrity failure: {error}"),
                )
                .await
                {
                    Ok(super::TerminalizeResult::Won) => report.requests.repaired += 1,
                    Ok(_) => report.requests.awaiting_outcome += 1,
                    Err(revoke_error) => {
                        report.requests.failed += 1;
                        tracing::warn!(request_doc_id, %error, %revoke_error,
                            "could not revoke corrupted expired execution");
                    }
                }
            }
            Err(error) => {
                report.requests.failed += 1;
                tracing::warn!(
                    request_doc_id,
                    request_id = %row.request_id,
                    session_id,
                    execution_generation = expected_generation,
                    %error,
                    "failed canonical expired-generation recovery"
                );
            }
        }
    }

    Ok(report)
}

/// Missing replica dependencies and access/storage failures are not proof of
/// corruption. Only typed contradictory or malformed immutable facts authorize
/// the model's metadata-only revocation escape.
fn definitive_output_corruption(error: &anyhow::Error) -> bool {
    use gents_protocol::output::recovery::RecoveryPlanError;
    use gents_protocol::output::ReconstructionError;
    RecoveryPlanError::in_chain(error.as_ref())
        .is_some_and(RecoveryPlanError::is_definitive_corruption)
        || ReconstructionError::in_chain(error.as_ref())
            .is_some_and(ReconstructionError::is_definitive_corruption)
}

/// Resolve only identities provided by the validated runtime snapshot.
pub(super) fn configured_agent_accesses(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
) -> Result<std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>> {
    Ok(configured_agent_accesses_with_skips(node, node_did, identities)?.0)
}

fn configured_agent_accesses_with_skips(
    node: &std::sync::Arc<EmbeddedNode>,
    node_did: &str,
    identities: &[std::sync::Arc<dyn gents_store::identity::NodeIdentity>],
) -> Result<(
    std::collections::BTreeMap<String, gents_store::config_client::ConfigAccess>,
    usize,
)> {
    anyhow::ensure!(
        node.node_identity_did() == Some(node_did),
        "recovery node identity mismatch"
    );
    let mut accesses = std::collections::BTreeMap::new();
    let mut signing_skipped = 0usize;
    for identity in identities {
        let did = identity.did();
        anyhow::ensure!(
            did != node_did,
            "runtime identity cannot recover agent work"
        );
        let actor = identity::Did::new(did)?;
        let access = match gents_store::config_client::ConfigAccess::local_managed_agent(
            node.clone(),
            actor,
            identity.as_ref(),
        ) {
            Ok(access) => access,
            Err(error) => {
                signing_skipped += 1;
                tracing::warn!(agent_did = %did, %error, "agent recovery signing capability unavailable");
                continue;
            }
        };
        anyhow::ensure!(
            accesses.insert(did.to_owned(), access).is_none(),
            "duplicate recovery agent identity"
        );
    }
    Ok((accesses, signing_skipped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request::lifecycle::test_support::{agent_identity, test_node};
    use crate::test_support::{ClaimedRequest, Stage};

    #[nuclei::test]
    async fn unexpired_lease_rows_are_surfaced_in_recovery_report() {
        let (node, home, identity, agent) = test_node().await;
        let _lifecycle = ClaimedRequest::self_signed(&home, &agent)
            .backend("lease-test")
            .drive(Stage::Executing)
            .await
            .lifecycle;
        let managed = agent_identity(&identity, &agent);

        let report = RequestLifecycle::recover_all_with_identities_at(
            &node,
            identity.did(),
            &[managed],
            chrono::Utc::now(),
        )
        .await
        .unwrap();

        assert_eq!(report.requests_recovered, 0);
        assert_eq!(report.requests_awaiting_outcome, 1);
        assert_eq!(report.signing_skipped, 0);
    }

    #[nuclei::test]
    async fn missing_agent_signing_capability_increments_signing_skipped() {
        let (node, _home, identity, _agent) = test_node().await;
        let unsigned: std::sync::Arc<dyn gents_store::identity::NodeIdentity> =
            std::sync::Arc::new(gents_store::identity::KeyIdentity::generate().unwrap());

        let report = RequestLifecycle::recover_all_with_identities_at(
            &node,
            identity.did(),
            &[unsigned],
            chrono::Utc::now(),
        )
        .await
        .unwrap();

        assert_eq!(report.signing_skipped, 1);
        assert_eq!(report.requests_recovered, 0);
    }
}
