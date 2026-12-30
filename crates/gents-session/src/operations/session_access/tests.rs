use super::*;
use gents_protocol::operations::session::SessionRef;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use gents_store::test_support::grant_operator_user;

use crate::test_support::delegated_local_access;

async fn session_visible(access: &ConfigAccess, session_doc: &str) -> bool {
    let query = format!(
        r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
        escape_graphql_string(session_doc)
    );
    access.execute(&query).await.unwrap()["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .len()
        == 1
}

fn access_input(
    reference: SessionRef,
    subject_did: &str,
    role: SessionAccessRole,
) -> SessionAccessInput {
    SessionAccessInput {
        session: reference,
        subject_did: subject_did.to_owned(),
        role,
    }
}

#[nuclei::test]
async fn session_access_grants_lists_revokes_and_revives_native_roles() {
    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-access-roles",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "session-access-roles-session";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-access-roles-seed",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();
    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let grantee = KeyIdentity::load_or_create(directory.path().join("grantee.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &grantee,
    )
    .await;
    let owner_local = delegated_local_access(&home, &home.user).await;
    let grantee_access = home.store.client_access(&grantee);
    let manager = KeyIdentity::load_or_create(directory.path().join("manager.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &manager,
    )
    .await;
    home.user_access
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "administrator",
            &manager.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let manager_local = delegated_local_access(&home, &manager).await;
    let nodes = manager_local.execute("{ Node { _docID } }").await.unwrap();
    assert!(nodes["data"]["Node"].as_array().unwrap().is_empty());
    let list_input = SessionAccessListInput {
        session: Some(reference.clone()),
        include_revoked: false,
    };

    assert!(!session_visible(&grantee_access, &session_doc).await);

    let ConfigAccess::Graphql(endpoint) = home.store.client_access(&home.user) else {
        unreachable!("TestStore serves a GraphQL client endpoint");
    };
    let routed = ConfigAccess::local_as(
        home.store.node.clone(),
        identity::Did::new(home.user.did()).unwrap(),
    )
    .with_client_signed_writes_through(endpoint)
    .unwrap();
    let reader_input = access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader);
    let fault = grant(&routed, &reader_input).await.unwrap_err();
    assert!(gents_store::config_client::runtime_route::is_runtime_route_error(&fault));

    let reader = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(reader.grant.role, SessionAccessRole::Reader);
    assert_eq!(reader.grant.subject_did, grantee.did());
    assert_eq!(reader.grant.granted_by_did, home.user.did());
    assert!(reader.grant.active());
    assert!(reader.keeps_read);
    assert!(!reader.keeps_reply);
    assert!(session_visible(&grantee_access, &session_doc).await);
    let reader_doc = reader.grant.doc_id.clone();

    let repeated = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(repeated.grant.doc_id, reader_doc);
    let active = list(&home.user_access, &list_input).await.unwrap();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0].doc_id, reader_doc);
    let grantee_active = list(&grantee_access, &list_input).await.unwrap();
    assert_eq!(grantee_active.len(), 1);

    let revoked = revoke(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert!(!revoked.kept_read);
    assert!(!revoked.kept_reply);
    assert!(!session_visible(&grantee_access, &session_doc).await);
    assert!(list(&home.user_access, &list_input)
        .await
        .unwrap()
        .is_empty());
    let history = list(
        &home.user_access,
        &SessionAccessListInput {
            session: Some(reference.clone()),
            include_revoked: true,
        },
    )
    .await
    .unwrap();
    assert_eq!(history.len(), 1);
    assert!(history[0].revoked_at.is_some());
    assert_eq!(history[0].revoked_by_did.as_deref(), Some(manager.did()));

    let revived = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(revived.grant.doc_id, reader_doc);
    assert!(revived.grant.active());
    assert_eq!(list(&home.user_access, &list_input).await.unwrap().len(), 1);
    assert!(session_visible(&grantee_access, &session_doc).await);

    let replier = grant(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(replier.keeps_read);
    assert!(replier.keeps_reply);
    assert!(session_visible(&grantee_access, &session_doc).await);

    let reader_removed = revoke(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert!(reader_removed.kept_read);
    assert!(reader_removed.kept_reply);
    assert!(session_visible(&grantee_access, &session_doc).await);

    let replier_removed = revoke(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(!replier_removed.kept_read);
    assert!(!replier_removed.kept_reply);
    assert!(!session_visible(&grantee_access, &session_doc).await);

    home.store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn cross_manager_revive_and_regrant_succeeds() {
    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-access-cross-manager",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "session-access-cross-manager-session";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-access-cross-manager-seed",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();
    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let grantee = KeyIdentity::load_or_create(directory.path().join("grantee.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &grantee,
    )
    .await;
    let manager = KeyIdentity::load_or_create(directory.path().join("manager.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &manager,
    )
    .await;
    home.user_access
        .add_actor_relationship(
            "Agent",
            &agent_doc,
            "administrator",
            &manager.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let owner_local = delegated_local_access(&home, &home.user).await;
    let manager_local = delegated_local_access(&home, &manager).await;
    let grantee_access = home.store.client_access(&grantee);
    let list_input = SessionAccessListInput {
        session: Some(reference.clone()),
        include_revoked: false,
    };

    // Manager A (session owner) creates Reader; Manager B revokes, revives, and re-grants.
    let created_reader = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    let reader_doc = created_reader.grant.doc_id.clone();

    let revoked_by_manager = revoke(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert!(!revoked_by_manager.kept_read);
    assert!(!session_visible(&grantee_access, &session_doc).await);

    let revived_by_manager = grant(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(revived_by_manager.grant.doc_id, reader_doc);
    assert!(revived_by_manager.grant.active());
    assert!(revived_by_manager.keeps_read);
    assert!(!revived_by_manager.keeps_reply);
    assert!(session_visible(&grantee_access, &session_doc).await);

    let regranted_by_manager = grant(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(regranted_by_manager.grant.doc_id, reader_doc);
    assert!(regranted_by_manager.grant.active());
    assert_eq!(list(&home.user_access, &list_input).await.unwrap().len(), 1);

    // Manager B creates Replier; Manager A revokes, revives, and idempotently re-grants.
    let created_replier = grant(
        &manager_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    let replier_doc = created_replier.grant.doc_id.clone();
    assert!(created_replier.keeps_read);
    assert!(created_replier.keeps_reply);

    let revoked_by_owner = revoke(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(revoked_by_owner.kept_read);
    assert!(!revoked_by_owner.kept_reply);

    let revived_by_owner = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert_eq!(revived_by_owner.grant.doc_id, replier_doc);
    assert!(revived_by_owner.grant.active());
    assert!(revived_by_owner.keeps_read);
    assert!(revived_by_owner.keeps_reply);

    let regranted_by_owner = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert_eq!(regranted_by_owner.grant.doc_id, replier_doc);
    assert!(regranted_by_owner.grant.active());
    assert_eq!(list(&home.user_access, &list_input).await.unwrap().len(), 2);

    home.store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn receipts_account_for_native_acp_read_access() {
    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-access-native-read",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "session-access-native-read-session";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-access-native-read-seed",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, _agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();
    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let native_reader =
        KeyIdentity::load_or_create(directory.path().join("native-reader.key"), None).unwrap();
    grant_operator_user(
        &home.store.node,
        home.store.node_identity.as_ref(),
        &native_reader,
    )
    .await;
    home.user_access
        .add_actor_relationship(
            "AgentSession",
            &session_doc,
            "reader",
            &native_reader.did().parse().unwrap(),
        )
        .await
        .unwrap();
    let owner_local = delegated_local_access(&home, &home.user).await;
    let native_reader_access = home.store.client_access(&native_reader);

    let replier = grant(
        &owner_local,
        &access_input(
            reference.clone(),
            native_reader.did(),
            SessionAccessRole::Replier,
        ),
    )
    .await
    .unwrap();
    assert!(replier.keeps_read);
    assert!(replier.keeps_reply);

    let revoked = revoke(
        &owner_local,
        &access_input(
            reference.clone(),
            native_reader.did(),
            SessionAccessRole::Replier,
        ),
    )
    .await
    .unwrap();
    assert!(revoked.kept_read);
    assert!(!revoked.kept_reply);
    assert!(session_visible(&native_reader_access, &session_doc).await);

    let agent_replier = grant(
        &owner_local,
        &access_input(
            reference.clone(),
            &binding.agent_did,
            SessionAccessRole::Replier,
        ),
    )
    .await
    .unwrap();
    assert!(agent_replier.keeps_read);
    assert!(agent_replier.keeps_reply);

    let agent_revoked = revoke(
        &owner_local,
        &access_input(
            reference.clone(),
            &binding.agent_did,
            SessionAccessRole::Replier,
        ),
    )
    .await
    .unwrap();
    assert!(agent_revoked.kept_read);
    assert!(!agent_revoked.kept_reply);

    home.store.node.shutdown().await.unwrap();
}

struct DeliveryTarget<'a> {
    session_id: &'a str,
    session_doc: &'a str,
    agent_doc: &'a str,
}

async fn submit_session_request(
    signed_home: &gents_documents::test_support::SignedHome,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    identity: &KeyIdentity,
    access: &ConfigAccess,
    target: &DeliveryTarget<'_>,
    request_id: &str,
) -> anyhow::Result<crate::test_support::ClaimedRequest> {
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(
            signed_home.node_did(),
            signed_home.user.did(),
            &binding.agent_did,
            target.session_id,
        ),
        "Follow-up in shared session",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(identity.did()),
    );
    create.session_doc_id = Some(target.session_doc.to_owned());
    create.agent_doc_id = Some(target.agent_doc.to_owned());
    crate::request::admission::sign_agent_request_create(identity, &mut create).await?;
    crate::request::lifecycle::client::submit_client_request(access, &create).await?;
    let escaped = escape_graphql_string(request_id);
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{request_id: {{_eq: "{escaped}"}}}}) {{ _docID }} }}"#
        ))
        .await
        .unwrap();
    let doc_id = response["data"]["AgentRequest"][0]["_docID"]
        .as_str()
        .expect("submitted request has a document ID")
        .to_owned();
    Ok(
        crate::test_support::ClaimedRequest::existing(signed_home, binding, &doc_id)
            .drive(crate::test_support::Stage::Admitted)
            .await,
    )
}

fn assert_access_denied(error: &anyhow::Error, context: &str) {
    assert!(
        gents_store::config_client::access_error(error.as_ref())
            .is_some_and(|access| access.is_permission_denied() || access.is_create_refused()),
        "{context}: expected typed permission or create-gate refusal, got {error:#}"
    );
}

fn assert_submission_rejected(error: &anyhow::Error, context: &str) {
    assert!(
        matches!(
            error.downcast_ref::<crate::request::lifecycle::client::ClientSubmissionError>(),
            Some(crate::request::lifecycle::client::ClientSubmissionError::Rejected(_))
        ),
        "{context}: expected typed ClientSubmissionError::Rejected, got {error:#}"
    );
}

async fn assert_raw_request_create_refused(
    signed_home: &gents_documents::test_support::SignedHome,
    binding: &gents_protocol::agent_identity::AgentIdentityBinding,
    access: &ConfigAccess,
    target: &DeliveryTarget<'_>,
    request_id: &str,
    context: &str,
) {
    let node_did = signed_home.node_did();
    let requester_did = signed_home.user.did();
    let agent_did = binding.agent_did.as_str();
    let session_id = target.session_id;
    let session_doc = target.session_doc;
    let agent_doc = target.agent_doc;
    let error = access
        .transact_write("test.session_access.raw_request_denied", |txn| {
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
                    &serde_json::json!({
                        "input": {
                            "_filed_underID": session_doc,
                            "request_id": request_id,
                            "purpose": "normal",
                            "node_did": node_did,
                            "requester_did": requester_did,
                            "agent_did": agent_did,
                            "session_id": session_id,
                            "session_doc_id": session_doc,
                            "agent_doc_id": agent_doc,
                            "content": "ungranted delivery",
                            "lifecycle_state": "pending",
                            "execution_origin": "interactive",
                            "retry_key": request_id,
                            "created_at": "2026-12-01T00:00:00Z",
                        }
                    }),
                    gents_protocol::schemas::AGENT_REQUEST,
                )
                .await
            })
        })
        .await
        .unwrap_err();
    assert!(
        error.is_permission_denied() || error.is_create_refused(),
        "{context}: expected typed create-gate refusal, got {error:#}"
    );
}

#[nuclei::test]
async fn session_repliers_can_deliver_requests_and_non_repliers_are_refused() {
    use crate::request::lifecycle::{ClaimOutcome, RequestTerminalOutcome, TerminalizeResult};

    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-repliers-deliver",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "session-replier-delivery";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-replier-delivery-seed",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();
    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let node_doc = home
        .user_access
        .execute("{ Node { _docID } }")
        .await
        .unwrap()["data"]["Node"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let replier = KeyIdentity::load_or_create(directory.path().join("replier.key"), None).unwrap();
    let reader = KeyIdentity::load_or_create(directory.path().join("reader.key"), None).unwrap();
    let outsider =
        KeyIdentity::load_or_create(directory.path().join("outsider.key"), None).unwrap();
    for identity in [&replier, &reader, &outsider] {
        grant_operator_user(
            &home.store.node,
            home.store.node_identity.as_ref(),
            identity,
        )
        .await;
        home.user_access
            .add_actor_relationship(
                "Node",
                &node_doc,
                "runtime_reader",
                &identity.did().parse().unwrap(),
            )
            .await
            .unwrap();
    }
    let owner_local = delegated_local_access(&home, &home.user).await;
    let replier_access = home.store.client_access(&replier);
    let reader_access = home.store.client_access(&reader);
    let outsider_access = home.store.client_access(&outsider);

    assert!(!session_visible(&replier_access, &session_doc).await);
    assert!(!session_visible(&outsider_access, &session_doc).await);

    let target = DeliveryTarget {
        session_id,
        session_doc: &session_doc,
        agent_doc: &agent_doc,
    };

    let error = submit_session_request(
        &home,
        &binding,
        &replier,
        &replier_access,
        &target,
        "replier-before-grant",
    )
    .await
    .err()
    .expect("ungranted user must be refused delivering a request");
    assert_submission_rejected(&error, "ungranted user delivery");
    assert_raw_request_create_refused(
        &home,
        &binding,
        &replier_access,
        &target,
        "replier-before-grant-raw",
        "ungranted user raw request create",
    )
    .await;

    let error = submit_session_request(
        &home,
        &binding,
        &outsider,
        &outsider_access,
        &target,
        "outsider-delivery",
    )
    .await
    .err()
    .expect("outsider must be refused delivering a request");
    assert_submission_rejected(&error, "outsider delivery");
    assert_raw_request_create_refused(
        &home,
        &binding,
        &outsider_access,
        &target,
        "outsider-delivery-raw",
        "outsider raw request create",
    )
    .await;

    let reader_receipt = grant(
        &owner_local,
        &access_input(reference.clone(), reader.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert!(reader_receipt.keeps_read);
    assert!(!reader_receipt.keeps_reply);
    assert!(session_visible(&reader_access, &session_doc).await);
    let error = submit_session_request(
        &home,
        &binding,
        &reader,
        &reader_access,
        &target,
        "reader-delivery-refused",
    )
    .await
    .err()
    .expect("session reader must be refused delivering a request");
    assert_access_denied(&error, "session reader delivery");

    let replier_receipt = grant(
        &owner_local,
        &access_input(reference.clone(), replier.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(replier_receipt.keeps_read);
    assert!(replier_receipt.keeps_reply);
    let mut accepted = submit_session_request(
        &home,
        &binding,
        &replier,
        &replier_access,
        &target,
        "replier-delivery-accepted",
    )
    .await
    .expect("session replier must be admitted to deliver a request without Agent invoke");
    assert_eq!(
        accepted.lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let stream = crate::request::streaming::DefraStreamWriter::new_for_lifecycle(
        home.store.node.clone(),
        &accepted.lifecycle,
        std::time::Duration::ZERO,
    )
    .unwrap();
    accepted
        .lifecycle
        .begin_owned_execution(&stream)
        .await
        .unwrap();
    assert_eq!(
        accepted
            .lifecycle
            .terminalize_owned(
                RequestTerminalOutcome::Completed,
                gents_protocol::output::TerminalOutput::NoMessage,
                None,
            )
            .await
            .unwrap(),
        TerminalizeResult::Won
    );

    let interrupt_error = replier_access
        .transact_write("test.replier.interrupt_denied", |txn| {
            let session_doc = &session_doc;
            let node_did = home.node_did();
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: AgentSessionInterruptMutationInputArg!) { create_AgentSessionInterrupt(input: $input) { _docID } }",
                    &serde_json::json!({
                        "input": {
                            "_filed_underID": session_doc,
                            "session_doc_id": session_doc,
                            "session_id": session_id,
                            "node_did": node_did,
                            "generation": 1,
                            "interrupted_at": "2026-12-01T00:00:00Z",
                        }
                    }),
                    gents_protocol::schemas::AGENT_SESSION_INTERRUPT,
                )
                .await
            })
        })
        .await
        .unwrap_err();
    assert!(
        interrupt_error.is_permission_denied() || interrupt_error.is_create_refused(),
        "replier interrupt create failed for non-authorization reason: {interrupt_error:#}"
    );

    let goal_control_error = replier_access
        .transact_write("test.replier.goal_control_denied", |txn| {
            let session_doc = &session_doc;
            let node_did = home.node_did();
            let agent_did = &binding.agent_did;
            let replier_did = replier.did();
            Box::pin(async move {
                txn.execute_client_signed_create(
                    "mutation($input: AgentSessionGoalControlMutationInputArg!) { create_AgentSessionGoalControl(input: $input) { _docID } }",
                    &serde_json::json!({
                        "input": {
                            "_filed_underID": session_doc,
                            "command_id": "replier-goal-cmd",
                            "requester_did": replier_did,
                            "requester_peer_id": "peer-replier",
                            "node_did": node_did,
                            "agent_did": agent_did,
                            "session_id": session_id,
                            "session_doc_id": session_doc,
                            "intent_json": "{}",
                        }
                    }),
                    gents_protocol::schemas::AGENT_SESSION_GOAL_CONTROL,
                )
                .await
            })
        })
        .await
        .unwrap_err();
    assert!(
        goal_control_error.is_permission_denied() || goal_control_error.is_create_refused(),
        "replier goal_control create failed for non-authorization reason: {goal_control_error:#}"
    );

    let revoked = revoke(
        &owner_local,
        &access_input(reference.clone(), replier.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(!revoked.kept_read);
    assert!(!revoked.kept_reply);
    let error = submit_session_request(
        &home,
        &binding,
        &replier,
        &replier_access,
        &target,
        "replier-after-revoke",
    )
    .await
    .err()
    .expect("revoked replier must be refused delivering a request");
    assert_submission_rejected(&error, "revoked replier delivery");
    assert_raw_request_create_refused(
        &home,
        &binding,
        &replier_access,
        &target,
        "replier-after-revoke-raw",
        "revoked replier raw request create",
    )
    .await;

    let regranted = grant(
        &owner_local,
        &access_input(reference.clone(), replier.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();
    assert!(regranted.keeps_read);
    assert!(regranted.keeps_reply);
    let mut reaccepted = submit_session_request(
        &home,
        &binding,
        &replier,
        &replier_access,
        &target,
        "replier-after-regrant",
    )
    .await
    .expect("re-granted replier must be admitted to deliver a request");
    assert_eq!(
        reaccepted.lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );

    home.store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn session_access_grant_create_gate_blocks_squatting_and_hides_grants_from_runtime_reader() {
    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-access-create-gate",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "session-access-create-gate-session";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-access-create-gate-seed",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, _agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();
    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let node_doc = home
        .user_access
        .execute("{ Node { _docID } }")
        .await
        .unwrap()["data"]["Node"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let owner_local = delegated_local_access(&home, &home.user).await;
    let outsider =
        KeyIdentity::load_or_create(directory.path().join("outsider.key"), None).unwrap();
    let reader = KeyIdentity::load_or_create(directory.path().join("reader.key"), None).unwrap();
    let replier = KeyIdentity::load_or_create(directory.path().join("replier.key"), None).unwrap();
    let runtime_reader =
        KeyIdentity::load_or_create(directory.path().join("runtime-reader.key"), None).unwrap();
    for identity in [&outsider, &reader, &replier, &runtime_reader] {
        grant_operator_user(
            &home.store.node,
            home.store.node_identity.as_ref(),
            identity,
        )
        .await;
    }
    home.user_access
        .add_actor_relationship(
            "Node",
            &node_doc,
            "runtime_reader",
            &runtime_reader.did().parse().unwrap(),
        )
        .await
        .unwrap();

    grant(
        &owner_local,
        &access_input(reference.clone(), reader.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    grant(
        &owner_local,
        &access_input(reference.clone(), replier.did(), SessionAccessRole::Replier),
    )
    .await
    .unwrap();

    for (label, actor) in [
        ("outsider", &outsider),
        ("reader", &reader),
        ("replier", &replier),
        ("runtime_reader", &runtime_reader),
    ] {
        let access = home.store.client_access(actor);
        for with_parent in [true, false] {
            let mut input = serde_json::json!({
                "session_doc_id": session_doc,
                "node_did": home.node_did(),
                "session_id": session_id,
                "agent_did": binding.agent_did,
                "subject_did": outsider.did(),
                "role": "reader",
                "granted_by_did": actor.did(),
                "granted_at": "2026-12-01T00:00:00Z",
            });
            if with_parent {
                input["_filed_underID"] = serde_json::json!(session_doc);
            }
            let error = access
                .transact_write("test.session_access.squat_denied", |txn| {
                    let input = &input;
                    Box::pin(async move {
                        txn.execute_client_signed_create(
                            "mutation($input: SessionAccessGrantMutationInputArg!) { create_SessionAccessGrant(input: $input) { _docID } }",
                            &serde_json::json!({ "input": input }),
                            gents_protocol::schemas::SESSION_ACCESS_GRANT,
                        )
                        .await
                    })
                })
                .await
                .unwrap_err();
            assert!(
                error.is_permission_denied() || error.is_create_refused(),
                "{label} (with_parent={with_parent}) failed for non-authorization reason: {error:#}"
            );
        }
    }

    let runtime_reader_access = home.store.client_access(&runtime_reader);
    let runtime_grants = list(
        &runtime_reader_access,
        &SessionAccessListInput {
            session: None,
            include_revoked: true,
        },
    )
    .await
    .unwrap();
    assert!(runtime_grants.is_empty(), "{runtime_grants:?}");

    home.store.node.shutdown().await.unwrap();
}

#[nuclei::test]
async fn session_access_rejects_invalid_did_and_touches_exact_requester_scoped_session() {
    let directory = tempfile::tempdir().unwrap();
    let home = gents_documents::test_support::SignedHome::start(
        "session-access-scoped-doc",
        crate::test_support::no_lifecycle_plugins(),
    )
    .await;
    let binding = gents_inference::test_support::default_agent(&home).await;
    let session_id = "shared-session-id";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "session-access-scoped-seed-1",
        RequestScope::new(
            home.node_did(),
            home.user.did(),
            &binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.user.did()),
    );
    let (session_doc, _agent_doc) =
        crate::request::lifecycle::client::reserve_client_targets(&home.user_access, &seed)
            .await
            .map_err(|error| anyhow::anyhow!("{error}"))
            .unwrap();

    let second_user =
        KeyIdentity::load_or_create(directory.path().join("second-user.key"), None).unwrap();
    let grantee = KeyIdentity::load_or_create(directory.path().join("grantee.key"), None).unwrap();
    for identity in [&second_user, &grantee] {
        grant_operator_user(
            &home.store.node,
            home.store.node_identity.as_ref(),
            identity,
        )
        .await;
    }

    let reference = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let owner_local = delegated_local_access(&home, &home.user).await;
    let invalid_grant = grant(
        &owner_local,
        &access_input(reference.clone(), "not-a-did", SessionAccessRole::Reader),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        invalid_grant,
        SessionOperationError::InvalidDid {
            field: "subject_did",
            ..
        }
    ));
    let invalid_revoke = revoke(
        &owner_local,
        &access_input(reference.clone(), "not-a-did", SessionAccessRole::Reader),
    )
    .await
    .unwrap_err();
    assert!(matches!(
        invalid_revoke,
        SessionOperationError::InvalidDid {
            field: "subject_did",
            ..
        }
    ));

    let wrong_requester = SessionRef {
        node_did: home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(second_user.did().to_owned()),
    };
    let mismatch = grant(
        &owner_local,
        &access_input(wrong_requester, grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(mismatch, SessionOperationError::NotFound { .. }),
        "expected NotFound for mismatched requester_did, got {mismatch:?}"
    );

    let granted = grant(
        &owner_local,
        &access_input(reference.clone(), grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(granted.grant.session_doc_id, session_doc);
    let after_grant = home
        .user_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{ observation }} }}"#,
            escape_graphql_string(&session_doc)
        ))
        .await
        .unwrap()["data"]["AgentSession"][0]["observation"]["last_activity_at"]
        .as_str()
        .expect("grant touches AgentSession observation")
        .to_owned();

    let revoked = revoke(
        &owner_local,
        &access_input(reference, grantee.did(), SessionAccessRole::Reader),
    )
    .await
    .unwrap();
    assert_eq!(revoked.session_doc_id, session_doc);
    let after_revoke = home
        .user_access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{ observation }} }}"#,
            escape_graphql_string(&session_doc)
        ))
        .await
        .unwrap()["data"]["AgentSession"][0]["observation"]["last_activity_at"]
        .as_str()
        .expect("revoke touches AgentSession observation")
        .to_owned();
    assert!(
        after_revoke > after_grant,
        "revoke must advance observation.last_activity_at on the physical _docID ({after_grant} -> {after_revoke})"
    );

    home.store.node.shutdown().await.unwrap();
}
