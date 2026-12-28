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
