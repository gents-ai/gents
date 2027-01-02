use tauri::State;

use super::managed_server::co_hosted_runtime;
use crate::state::DesktopAppState;
use crate::types::{
    JoinHistoryView, JoinMemberView, JoinRequestDecideRequest, JoinRequestDecisionView,
    JoinRequestView,
};
use gents_store::client_error::BridgeError;
use gents_store::client_error::BridgeErrorCode;

/// Join requests are decided with the operator identity of the runtime this
/// desktop co-hosts; another node's requests are decided on that node.
const NOT_CO_HOSTED: &str =
    "Join requests can only be read and decided for the node this desktop runs.";
const NOT_PENDING: &str = "That request was already decided or has expired.";

#[tauri::command]
pub async fn desktop_join_requests_list(
    node_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<JoinRequestView>, BridgeError> {
    list_join_requests(&state, &node_did).await
}

#[tauri::command]
pub async fn desktop_join_request_decide(
    request: JoinRequestDecideRequest,
    state: State<'_, DesktopAppState>,
) -> Result<JoinRequestDecisionView, BridgeError> {
    decide_join_request(&state, request).await
}

#[tauri::command]
pub async fn desktop_join_members_list(
    node_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<Vec<JoinMemberView>, BridgeError> {
    list_join_members(&state, &node_did).await
}

#[tauri::command]
pub async fn desktop_join_history_read(
    node_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<JoinHistoryView, BridgeError> {
    read_join_history(&state, &node_did).await
}

async fn list_join_requests(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<Vec<JoinRequestView>, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, node_did).await? else {
        return Err(not_co_hosted());
    };
    crate::runtime_setup::run_bridge_on_edge(async move {
        let pending =
            gents_service::server_host::pending_managed_enrollments(&home, &target.graphql)
                .await
                .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;
        Ok(pending.into_iter().map(JoinRequestView::from).collect())
    })
    .await
}

async fn list_join_members(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<Vec<JoinMemberView>, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, node_did).await? else {
        return Err(not_co_hosted());
    };
    crate::runtime_setup::run_bridge_on_edge(async move {
        let members =
            gents_service::server_host::managed_enrollment_members(&home, &target.graphql)
                .await
                .map_err(query_error)?;
        Ok(members.into_iter().map(JoinMemberView::from).collect())
    })
    .await
}

async fn read_join_history(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<JoinHistoryView, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, node_did).await? else {
        return Err(not_co_hosted());
    };
    crate::runtime_setup::run_bridge_on_edge(async move {
        gents_service::server_host::managed_enrollment_history(&home, &target.graphql)
            .await
            .map(JoinHistoryView::from)
            .map_err(query_error)
    })
    .await
}

async fn decide_join_request(
    state: &DesktopAppState,
    request: JoinRequestDecideRequest,
) -> Result<JoinRequestDecisionView, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, &request.node_did).await? else {
        return Err(not_co_hosted());
    };
    crate::runtime_setup::run_bridge_on_edge(async move {
        let decided = match request.decision.into() {
            gents_service::server_host::ManagedEnrollmentDecision::Approve {
                lease_seconds,
                level,
            } => {
                gents_service::server_host::admit_managed_enrollment(
                    &home,
                    &target.graphql,
                    &request.request_id,
                    lease_seconds,
                    &level,
                )
                .await
            }
            decision => {
                gents_service::server_host::decide_managed_enrollment(
                    &home,
                    &target.graphql,
                    &request.request_id,
                    decision,
                )
                .await
            }
        };
        decided
            .map(JoinRequestDecisionView::from)
            .map_err(decision_error)
    })
    .await
}

fn not_co_hosted() -> BridgeError {
    BridgeError::new(BridgeErrorCode::Unsupported, NOT_CO_HOSTED)
}

fn query_error(error: anyhow::Error) -> BridgeError {
    BridgeError::untyped(format!("{error:#}"))
}

fn decision_error(error: anyhow::Error) -> BridgeError {
    if gents_service::enrollment_admin::EnrollmentDecisionRejected::in_chain(error.as_ref())
        .is_some_and(|rejected| {
            rejected.code
                == Some(gents_protocol::enrollment::EnrollmentDecisionRefusalCode::NotPending)
        })
    {
        BridgeError::new(BridgeErrorCode::NotFound, NOT_PENDING)
    } else {
        BridgeError::untyped(format!("{error:#}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::JoinRequestDecision;
    use gents_protocol::enrollment::{
        EnrollmentDecisionRefusalCode, MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
    };
    use gents_service::enrollment_admin::EnrollmentDecisionRejected;
    use gents_service::server_host::ManagedEnrollmentDecision;
    use gents_service::server_host::ManagedEnrollmentHistory;
    use gents_service::server_host::ManagedEnrollmentHistoryEntry;
    use gents_service::server_host::ManagedEnrollmentHistoryState;
    use gents_service::server_host::ManagedEnrollmentMember;
    use gents_service::server_host::ManagedPendingEnrollment;

    fn remote_only_state() -> (tempfile::TempDir, DesktopAppState) {
        let temp = tempfile::tempdir().expect("tempdir");
        let config = crate::config::BridgeConfig {
            home: crate::config::HomePolicy::FixedRoot(temp.path().join("desktop")),
            bootstrap: crate::config::BootstrapPolicy::PairedRemoteOnly,
            store_key_custody: gents_store::local::store_key::StoreKeyCustodyChoice::File,
            ..Default::default()
        };
        let policy = crate::state::resolve_policy(&config, None).expect("policy");
        (temp, DesktopAppState::new(policy))
    }

    #[tokio::test]
    async fn a_node_this_desktop_does_not_run_is_unavailable() {
        let (_temp, state) = remote_only_state();
        let listed = list_join_requests(&state, "did:key:z6MkElsewhere")
            .await
            .expect_err("no co-hosted runtime");
        assert_eq!(listed.code, BridgeErrorCode::Unsupported);
        assert_eq!(listed.message, NOT_CO_HOSTED);
        let members = list_join_members(&state, "did:key:z6MkElsewhere")
            .await
            .expect_err("no co-hosted runtime");
        assert_eq!(members.code, BridgeErrorCode::Unsupported);
        let history = read_join_history(&state, "did:key:z6MkElsewhere")
            .await
            .expect_err("no co-hosted runtime");
        assert_eq!(history.code, BridgeErrorCode::Unsupported);
        let decided = decide_join_request(
            &state,
            JoinRequestDecideRequest {
                node_did: "did:key:z6MkElsewhere".into(),
                request_id: "request".into(),
                decision: JoinRequestDecision::Deny,
            },
        )
        .await
        .expect_err("no co-hosted runtime");
        assert_eq!(decided.code, BridgeErrorCode::Unsupported);
    }

    #[test]
    fn decisions_translate_to_the_operator_api() {
        let approve: JoinRequestDecideRequest = serde_json::from_value(serde_json::json!({
            "nodeDid": "did:key:z6MkNode",
            "requestId": "request",
            "decision": {
                "kind": "approve",
                "leaseSeconds": MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
                "level": {"level": "operator"},
            },
        }))
        .expect("approve request");
        assert_eq!(
            ManagedEnrollmentDecision::from(approve.decision),
            ManagedEnrollmentDecision::Approve {
                lease_seconds: MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
                level: gents_protocol::operations::p2p::EnrollmentLevel::Operator,
            }
        );
        let participant: JoinRequestDecision = serde_json::from_value(serde_json::json!({
            "kind": "approve",
            "leaseSeconds": 3600,
            "level": {"level": "participant", "agents": ["worker"]},
        }))
        .expect("participant");
        assert_eq!(
            ManagedEnrollmentDecision::from(participant),
            ManagedEnrollmentDecision::Approve {
                lease_seconds: 3600,
                level: gents_protocol::operations::p2p::EnrollmentLevel::Participant {
                    agents: vec!["worker".into()],
                },
            }
        );
        assert!(
            serde_json::from_value::<JoinRequestDecideRequest>(serde_json::json!({
                "nodeDid": "did:key:z6MkNode",
                "requestId": "request",
                "decision": {
                    "kind": "approve",
                    "leaseSeconds": MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
                },
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<JoinRequestDecideRequest>(serde_json::json!({
                "nodeDid": "did:key:z6MkNode",
                "requestId": "request",
                "decision": {
                    "kind": "approve",
                    "leaseSeconds": MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
                    "level": {"level": "participant"},
                },
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<JoinRequestDecideRequest>(serde_json::json!({
                "nodeDid": "did:key:z6MkNode",
                "requestId": "request",
                "decision": {
                    "kind": "approve",
                    "leaseSeconds": MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS,
                    "level": {"level": "operator"},
                    "agents": ["agent-a"],
                },
            }))
            .is_err()
        );
        assert!(
            serde_json::from_value::<JoinRequestDecideRequest>(serde_json::json!({
                "nodeDid": "did:key:z6MkNode",
                "requestId": "request",
                "decision": { "kind": "deny" },
                "unexpected": true,
            }))
            .is_err()
        );
        let deny: JoinRequestDecision =
            serde_json::from_value(serde_json::json!({ "kind": "deny" })).expect("deny");
        assert_eq!(
            ManagedEnrollmentDecision::from(deny),
            ManagedEnrollmentDecision::Deny
        );
        let revoke: JoinRequestDecision =
            serde_json::from_value(serde_json::json!({ "kind": "revoke" })).expect("revoke");
        assert_eq!(
            ManagedEnrollmentDecision::from(revoke),
            ManagedEnrollmentDecision::Revoke
        );
        assert!(serde_json::from_value::<JoinRequestDecision>(
            serde_json::json!({ "kind": "renew" })
        )
        .is_err());
    }

    #[test]
    fn pending_requests_keep_their_fields_on_the_wire() {
        let view = JoinRequestView::from(ManagedPendingEnrollment {
            request_id: "request".into(),
            network_id: "network".into(),
            candidate_did: "did:key:z6MkCandidate".into(),
            candidate_peer: "peer".into(),
            candidate_name: Some("Ivan's laptop".into()),
            owner_node_did: "did:key:z6MkOwner".into(),
            expires_at: "2026-11-05T00:00:00Z".into(),
            profile: Some("client".into()),
            issued_at: None,
        });
        assert_eq!(
            serde_json::to_value(view).expect("serialize"),
            serde_json::json!({
                "requestId": "request",
                "networkId": "network",
                "candidateDid": "did:key:z6MkCandidate",
                "candidatePeer": "peer",
                "candidateName": "Ivan's laptop",
                "ownerNodeDid": "did:key:z6MkOwner",
                "expiresAt": "2026-11-05T00:00:00Z",
                "profile": "client",
                "issuedAt": null,
            })
        );
    }

    #[test]
    fn members_keep_their_fields_on_the_wire() {
        let view = JoinMemberView::from(ManagedEnrollmentMember {
            request_id: "request".into(),
            network_id: "network".into(),
            candidate_did: "did:key:z6MkCandidate".into(),
            candidate_peer: "peer".into(),
            profile: "client".into(),
            authorization_expires_at: "2026-12-05T00:00:00Z".into(),
            level: Some(gents_protocol::operations::p2p::EnrollmentLevel::Peer),
        });
        assert_eq!(
            serde_json::to_value(view).expect("serialize"),
            serde_json::json!({
                "requestId": "request",
                "networkId": "network",
                "candidateDid": "did:key:z6MkCandidate",
                "candidatePeer": "peer",
                "profile": "client",
                "authorizationExpiresAt": "2026-12-05T00:00:00Z",
                "level": {"level":"peer"},
            })
        );
    }

    #[test]
    fn history_keeps_its_fields_and_limits_on_the_wire() {
        let view = JoinHistoryView::from(ManagedEnrollmentHistory {
            history: vec![ManagedEnrollmentHistoryEntry {
                request_id: "request".into(),
                candidate_did: "did:key:z6MkCandidate".into(),
                candidate_peer: "peer".into(),
                profile: "client".into(),
                state: ManagedEnrollmentHistoryState::Revoked,
                level: Some(gents_protocol::operations::p2p::EnrollmentLevel::Operator),
                decided_at: "2026-11-01T00:00:00Z".into(),
                decided_by: "did:key:z6MkOperator".into(),
                revoked_at: Some("2026-11-05T00:00:00Z".into()),
                revoked_by: Some("did:key:z6MkOperator".into()),
                expired_at: None,
            }],
            observed_count: 73,
            limit: 50,
            omits_superseded: true,
            conflicts_omitted: false,
        });
        assert_eq!(
            serde_json::to_value(view).expect("serialize"),
            serde_json::json!({
                "history": [{
                    "requestId": "request",
                    "candidateDid": "did:key:z6MkCandidate",
                    "candidatePeer": "peer",
                    "profile": "client",
                    "state": "revoked",
                    "level": {"level":"operator"},
                    "decidedAt": "2026-11-01T00:00:00Z",
                    "decidedBy": "did:key:z6MkOperator",
                    "revokedAt": "2026-11-05T00:00:00Z",
                    "revokedBy": "did:key:z6MkOperator",
                    "expiredAt": null,
                }],
                "observedCount": 73,
                "limit": 50,
                "omitsSuperseded": true,
                "conflictsOmitted": false,
            })
        );
    }

    #[test]
    fn a_lapsed_approval_reads_as_ended_history() {
        let entry: ManagedEnrollmentHistoryEntry = serde_json::from_value(serde_json::json!({
            "request_id": "request", "candidate_did": "did:key:z6MkCandidate",
            "candidate_peer": "peer", "profile": "client", "state": "expired",
            "decided_at": "2026-11-01T00:00:00Z", "decided_by": "did:key:z6MkOperator",
            "revoked_at": null, "revoked_by": null, "expired_at": "2026-11-02T00:00:00Z",
        }))
        .expect("expired entry");
        let view = crate::types::JoinHistoryEntryView::from(entry);
        assert_eq!(view.state, crate::types::JoinHistoryState::Expired);
        assert_eq!(view.expired_at.as_deref(), Some("2026-11-02T00:00:00Z"));
        let older: ManagedEnrollmentHistoryEntry = serde_json::from_value(serde_json::json!({
            "request_id": "request", "candidate_did": "did:key:z6MkCandidate",
            "candidate_peer": "peer", "profile": "client", "state": "approved",
            "decided_at": "2026-11-01T00:00:00Z", "decided_by": "did:key:z6MkOperator",
            "revoked_at": null, "revoked_by": null,
        }))
        .expect("entry from a runtime before expiry was reported");
        assert_eq!(older.expired_at, None);
    }

    #[test]
    fn a_request_no_longer_pending_reads_as_not_found() {
        let refused = |code| {
            anyhow::Error::from(EnrollmentDecisionRejected {
                status: net::http::StatusCode::CONFLICT,
                message: "request is not pending".into(),
                code,
            })
        };
        let gone = decision_error(refused(Some(EnrollmentDecisionRefusalCode::NotPending)));
        assert_eq!(gone.code, BridgeErrorCode::NotFound);
        assert_eq!(gone.message, NOT_PENDING);
        let conflicted = decision_error(refused(Some(EnrollmentDecisionRefusalCode::Conflicted)));
        assert_eq!(conflicted.code, BridgeErrorCode::Unknown);
        assert!(conflicted.message.contains("request is not pending"));
    }
}
