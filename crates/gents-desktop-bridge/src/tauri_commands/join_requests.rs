use tauri::{ipc::Channel, State};

use super::managed_server::co_hosted_runtime;
use crate::state::DesktopAppState;
use crate::types::{
    JoinHistoryView, JoinMemberView, JoinRequestDecideRequest, JoinRequestDecisionView,
    JoinRequestView, SharedHomeJoinRequest,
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
    let pending = gents_service::server_host::pending_managed_enrollments(&home, &target.graphql)
        .await
        .map_err(|error| BridgeError::untyped(format!("{error:#}")))?;
    Ok(pending.into_iter().map(JoinRequestView::from).collect())
}

async fn list_join_members(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<Vec<JoinMemberView>, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, node_did).await? else {
        return Err(not_co_hosted());
    };
    let members = gents_service::server_host::managed_enrollment_members(&home, &target.graphql)
        .await
        .map_err(query_error)?;
    Ok(members.into_iter().map(JoinMemberView::from).collect())
}

async fn read_join_history(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<JoinHistoryView, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, node_did).await? else {
        return Err(not_co_hosted());
    };
    gents_service::server_host::managed_enrollment_history(&home, &target.graphql)
        .await
        .map(JoinHistoryView::from)
        .map_err(query_error)
}

async fn decide_join_request(
    state: &DesktopAppState,
    request: JoinRequestDecideRequest,
) -> Result<JoinRequestDecisionView, BridgeError> {
    let Some((home, target)) = co_hosted_runtime(state, &request.node_did).await? else {
        return Err(not_co_hosted());
    };
    let decided = match request.decision.into() {
        gents_service::server_host::ManagedEnrollmentDecision::Approve { lease_seconds } => {
            #[cfg(feature = "vera")]
            if let Some(result) = approve_shared_home_request(
                state,
                &home,
                &target.graphql,
                &request.node_did,
                &request.request_id,
                lease_seconds,
            )
            .await?
            {
                return Ok(result);
            }
            gents_service::server_host::admit_managed_enrollment(
                &home,
                &target.graphql,
                &request.request_id,
                lease_seconds,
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
}

#[cfg(feature = "vera")]
async fn approve_shared_home_request(
    state: &DesktopAppState,
    home: &std::path::Path,
    graphql: &str,
    node_did: &str,
    request_id: &str,
    lease_seconds: u64,
) -> Result<Option<JoinRequestDecisionView>, BridgeError> {
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::recorded_device_group;

    let data = gents_service::home_state::default_data_dir(home);
    let Some((account, _)) =
        recorded_device_group(&data).map_err(|error| BridgeError::untyped(error.to_string()))?
    else {
        return Ok(None);
    };
    let pending = gents_service::server_host::pending_managed_enrollments(home, graphql)
        .await
        .map_err(query_error)?;
    let mut matching = pending
        .into_iter()
        .filter(|entry| entry.request_id == request_id);
    let Some(entry) = matching.next() else {
        return Ok(None);
    };
    if matching.next().is_some() {
        return Err(BridgeError::untyped(
            "The enrollment has conflicting requests.",
        ));
    }
    let Some(signed) = entry
        .signed_request
        .filter(|request| request.candidate_sealing_key.is_some())
    else {
        return Ok(None);
    };
    if signed.request_id != request_id || signed.candidate_did != entry.candidate_did {
        return Err(BridgeError::untyped(
            "The signed enrollment belongs to a different device.",
        ));
    }
    let endpoint = crate::state::current_core(state)
        .and_then(|core| core.operator_graphql(node_did))
        .ok_or_else(|| {
            BridgeError::untyped("Connect with the desktop that holds the account key.")
        })?;
    let access = ConfigAccess::Graphql(endpoint.clone());
    if access.client_held_signer_did() != Some(account.as_str()) {
        return Err(BridgeError::untyped(
            "Approve this pairing from the desktop that holds the account key.",
        ));
    }
    let outcome = gents_server::shared_home::pair_device(
        &endpoint,
        request_id,
        &entry.candidate_did,
        None,
        lease_seconds,
    )
    .await
    .map_err(query_error)?;
    Ok(Some(JoinRequestDecisionView {
        request_id: outcome.request_id,
        state: "approved".into(),
        delivery_pending: outcome.delivery_pending,
    }))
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
            },
        }))
        .expect("approve request");
        assert_eq!(
            ManagedEnrollmentDecision::from(approve.decision),
            ManagedEnrollmentDecision::Approve {
                lease_seconds: MAX_ENROLLMENT_AUTHORIZATION_LEASE_SECONDS
            }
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
            owner_node_did: "did:key:z6MkOwner".into(),
            expires_at: "2026-11-05T00:00:00Z".into(),
            profile: Some("client".into()),
            issued_at: None,
            signed_request: None,
        });
        assert_eq!(
            serde_json::to_value(view).expect("serialize"),
            serde_json::json!({
                "requestId": "request",
                "networkId": "network",
                "candidateDid": "did:key:z6MkCandidate",
                "candidatePeer": "peer",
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
                status: reqwest::StatusCode::CONFLICT,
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

#[tauri::command]
pub async fn desktop_shared_home_read(
    node_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<Option<crate::types::SharedHomeView>, BridgeError> {
    #[cfg(feature = "vera")]
    if let Some(home) = shared_home(&state, &node_did).await? {
        return Ok(Some(home.view));
    }
    let _ = (state, node_did);
    Ok(None)
}

#[tauri::command]
pub async fn desktop_shared_home_recover(
    node_did: String,
    confirm_data_loss: bool,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError> {
    if !confirm_data_loss {
        return Err(BridgeError::untyped(
            "Confirm that changes the backup never received may be lost.",
        ));
    }
    #[cfg(feature = "vera")]
    if let Some(home) = shared_home(&state, &node_did).await? {
        if home.view.active {
            return Err(BridgeError::untyped(
                "This device already validates the home.",
            ));
        }
        return gents_server::shared_home::recover_device(&home.endpoint)
            .await
            .map_err(query_error);
    }
    let _ = (state, node_did);
    Err(shared_home_unavailable())
}

#[tauri::command]
pub async fn desktop_shared_home_remove(
    node_did: String,
    device_did: String,
    state: State<'_, DesktopAppState>,
) -> Result<(), BridgeError> {
    #[cfg(feature = "vera")]
    if let Some(home) = shared_home(&state, &node_did).await? {
        if !home.view.active || !home.view.other_device_dids.contains(&device_did) {
            return Err(BridgeError::untyped(
                "Select a listed device from the active home.",
            ));
        }
        return gents_server::shared_home::remove_shared_device(
            &gents_store::config_client::ConfigAccess::Graphql(home.endpoint),
            &home.group,
            &device_did,
        )
        .await
        .map_err(query_error);
    }
    let _ = (state, node_did, device_did);
    Err(shared_home_unavailable())
}

fn shared_home_unavailable() -> BridgeError {
    BridgeError::new(
        BridgeErrorCode::Unsupported,
        "Open the shared home on the desktop that runs it and holds its account key.",
    )
}

#[cfg(feature = "vera")]
struct SharedHome {
    endpoint: gents_store::config_client::GraphqlEndpoint,
    group: String,
    view: crate::types::SharedHomeView,
}

#[cfg(feature = "vera")]
async fn shared_home(
    state: &DesktopAppState,
    node_did: &str,
) -> Result<Option<SharedHome>, BridgeError> {
    use gents_store::config_client::ConfigAccess;
    use gents_store::local::document_acp::{
        recorded_device_group, recorded_devices, recorded_shared_device_part, DevicePart,
    };

    let Some((home, _)) = co_hosted_runtime(state, node_did).await? else {
        return Ok(None);
    };
    let Some(endpoint) =
        crate::state::current_core(state).and_then(|core| core.operator_graphql(node_did))
    else {
        return Ok(None);
    };
    let data = gents_service::home_state::default_data_dir(&home);
    let local_record = |error: gents_store::local::document_acp::DocumentAcpError| {
        BridgeError::untyped(error.to_string())
    };
    let Some((account, group)) = recorded_device_group(&data).map_err(local_record)? else {
        return Ok(None);
    };
    let access = ConfigAccess::Graphql(endpoint.clone());
    if access.client_held_signer_did() != Some(account.as_str()) {
        return Ok(None);
    }
    let Some(part) = recorded_shared_device_part(&data).map_err(local_record)? else {
        return Ok(None);
    };
    let mut other_device_dids: Vec<_> = recorded_devices(&data)
        .map_err(local_record)?
        .into_iter()
        .filter_map(|device| (device.node != node_did).then_some(device.node))
        .collect();
    other_device_dids.sort_unstable();
    other_device_dids.dedup();
    Ok(Some(SharedHome {
        endpoint,
        group,
        view: crate::types::SharedHomeView {
            active: part == DevicePart::Active,
            other_device_dids,
        },
    }))
}

#[tauri::command]
pub fn desktop_shared_home_join_supported(state: State<'_, DesktopAppState>) -> bool {
    supports_shared_home_join(&state)
}

fn supports_shared_home_join(state: &DesktopAppState) -> bool {
    cfg!(feature = "vera")
        && state.policy.node_home.is_some()
        && state.policy.managed_server == crate::config::ManagedServerPolicy::Allowed
        && matches!(
            &state.policy.bootstrap,
            crate::config::BootstrapPolicy::LocalRuntimeAllowed { .. }
        )
}

#[tauri::command]
pub async fn desktop_shared_home_join(
    request: SharedHomeJoinRequest,
    progress: Channel<String>,
    state: State<'_, DesktopAppState>,
) -> Result<String, BridgeError> {
    #[cfg(feature = "vera")]
    if supports_shared_home_join(&state) {
        let home = state
            .policy
            .node_home
            .clone()
            .ok_or_else(shared_home_unavailable)?;
        let result = gents_server::shared_home::join_shared_home(
            gents_server::shared_home::JoinSharedHome {
                home,
                invitation: request.invitation.trim().to_owned(),
                account: request.account_did.trim().to_owned(),
                listen: None,
                node_name: request.node_name.trim().to_owned(),
                client_identity: Some(state.policy.desktop_paths.root().to_owned()),
                store_key_custody: state.policy.store_key_custody,
            },
            move |request| {
                if let Err(error) = progress.send(request.candidate_did.clone()) {
                    tracing::debug!(%error, "could not report the joining device");
                }
            },
        )
        .await
        .map_err(query_error)?;
        return Ok(result.node_did);
    }
    let _ = (state, request, progress);
    Err(shared_home_unavailable())
}
