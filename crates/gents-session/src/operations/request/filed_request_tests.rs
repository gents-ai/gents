use gents_protocol::operations::request::{MessageSendInput, RequestOperationError, RequestRef};
use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{GrantSet, KeyIdentity, NodeIdentity};
use serde_json::{json, Value};

use crate::request::binding::load_agent_request_with_access;
use crate::request::lifecycle::queue::{persisted_replacements_in_txn, PersistedReplacements};
use crate::request::lifecycle::{
    build_signed_client_request, ExecutionOrigin, RequestIdentity, RequestSigner, RequestSpec,
};
use crate::session::message::{read_session, AgentSessionReadArgs, ReadSession};
use crate::session::origin::{lineage, requests_caused_by_calls};
use crate::test_support::{file_row, no_lifecycle_plugins, AgentHome, ClaimedRequest, Stage};

/// Another User of the home, who files requests in sessions of its own.
struct OtherUser {
    access: ConfigAccess,
    did: String,
    _keys: tempfile::TempDir,
}

impl OtherUser {
    async fn enroll(home: &AgentHome) -> Self {
        let keys = tempfile::tempdir().unwrap();
        let key = KeyIdentity::load_or_create(keys.path().join("other.key"), None).unwrap();
        let runtime = ConfigAccess::local_as(home.node.clone(), home.node_did().parse().unwrap());
        GrantSet::OperatorUser
            .grant(&runtime, &key.did().parse().unwrap())
            .await
            .unwrap();
        Self {
            access: home.store.client_access(&key),
            did: key.did().to_owned(),
            _keys: keys,
        }
    }

    /// Files a request in `filed`, which `reader` reads, with `fields` over
    /// the defaults. Returns its document.
    async fn files(&self, home: &AgentHome, filed: &str, reader: &str, fields: Value) -> String {
        let mut row = json!({
            "purpose": "normal", "node_did": home.node_did(), "session_id": filed,
            "agent_did": self.did, "content": "other", "lifecycle_state": "failed",
            "created_at": "2026-01-01T00:00:00Z", "retry_key": uuid::Uuid::new_v4().to_string(),
        });
        for (name, value) in fields.as_object().unwrap() {
            row[name] = value.clone();
        }
        file_row(
            &self.access,
            home.node_did(),
            filed,
            reader,
            ("AgentRequest", gents_protocol::schemas::AGENT_REQUEST),
            row,
        )
        .await
    }
}

/// A request ID selects the requests filed in the session they name; two
/// sessions that each hold one are ambiguous.
#[nuclei::test]
async fn a_request_id_selects_requests_filed_in_the_session_they_name() {
    let home = AgentHome::start_with("filed-request-reads", no_lifecycle_plugins()).await;
    let own = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("shared", "own-session")
        .drive(Stage::Executing)
        .await;
    let other = OtherUser::enroll(&home).await;
    other
        .files(
            &home,
            "other-session",
            home.agent_did(),
            json!({ "request_id": "shared", "session_id": "own-session" }),
        )
        .await;
    let access = &home.agent_access;
    let request = RequestRef {
        node_did: home.node_did().to_owned(),
        requester_did: None,
        request_id: "shared".to_owned(),
    };

    let read = super::get(access, &request).await.unwrap();
    assert_eq!(read.doc_id.as_ref(), Some(&own.doc_id));
    let current = super::resolve_current(access, &request).await.unwrap();
    assert_eq!(current.unwrap().doc_id.as_ref(), Some(&own.doc_id));
    let bound = load_agent_request_with_access(access, "shared")
        .await
        .unwrap();
    assert_eq!(bound.unwrap().doc_id, own.doc_id);

    other
        .files(
            &home,
            "other-session",
            home.agent_did(),
            json!({ "request_id": "shared" }),
        )
        .await;
    assert!(matches!(
        super::get(access, &request).await,
        Err(RequestOperationError::Ambiguous { .. })
    ));
    assert!(matches!(
        super::resolve_current(access, &request).await,
        Err(RequestOperationError::Ambiguous { .. })
    ));
    assert!(load_agent_request_with_access(access, "shared")
        .await
        .is_err());
    home.node.shutdown().await.expect("node shutdown");
}

/// `agent read` resolves a request ID to a session that holds the request.
#[nuclei::test]
async fn an_agent_read_resolves_a_request_to_the_session_that_holds_it() {
    let home = AgentHome::start_with("filed-request-inspection", no_lifecycle_plugins()).await;
    let own = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("own", "own-session")
        .drive(Stage::Executing)
        .await;
    let caller = own.lifecycle.request().clone();
    OtherUser::enroll(&home)
        .await
        .files(
            &home,
            "other-session",
            home.agent_did(),
            json!({
                "request_id": "started", "session_id": "own-session",
                "requester_did": home.agent_did(),
            }),
        )
        .await;
    let args = AgentSessionReadArgs {
        request_id: Some("started".to_owned()),
        ..Default::default()
    };
    let read = read_session(&home.node, &caller, &Default::default(), &args)
        .await
        .unwrap();
    assert_eq!(read, ReadSession::RequestNotReadable);
    home.node.shutdown().await.expect("node shutdown");
}

/// A sender's request IDs are taken only by requests the sender holds.
#[nuclei::test]
async fn a_request_id_is_taken_by_the_senders_own_requests() {
    let home = AgentHome::start_with("filed-request-writers", no_lifecycle_plugins()).await;
    let node_did = home.node_did();
    let user = &home.user;
    let access = home.store.client_access(user);
    OtherUser::enroll(&home)
        .await
        .files(
            &home,
            "other-session",
            user.did(),
            json!({ "request_id": "chosen", "session_id": "own-session" }),
        )
        .await;

    super::read::ensure_request_id_fresh(&access, node_did, "chosen")
        .await
        .unwrap();
    let create = build_signed_client_request(
        &access,
        RequestSpec::new(
            RequestPurpose::Normal,
            RequestIdentity {
                requester_did: Some(user.did().to_owned()),
                request_id: "chosen".to_owned(),
                node_did: node_did.to_owned(),
                agent_did: home.agent_did().to_owned(),
                session_id: "own-session".to_owned(),
                content: "hello".to_owned(),
                execution_origin: ExecutionOrigin::Interactive,
                created_at: "2026-01-01T00:00:00Z".to_owned(),
            },
            AgentRequestAdmissionRecord::client(user.did()),
        ),
        RequestSigner::Identity(user),
    )
    .await
    .unwrap();
    let persisted = access
        .transact_readonly("test.persisted_replacements", |txn| {
            let creates = std::slice::from_ref(&create);
            Box::pin(
                async move { persisted_replacements_in_txn(txn, node_did, creates, None).await },
            )
        })
        .await
        .unwrap();
    assert_eq!(persisted, PersistedReplacements::None);

    let sent = super::send(
        &access,
        user,
        MessageSendInput {
            node_did: node_did.to_owned(),
            session_id: Some("own-session".to_owned()),
            agent_did: Some(home.agent_did().to_owned()),
            request_id: Some("chosen".to_owned()),
            content: "hello".to_owned(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(sent.request_id, "chosen");
    assert!(
        super::read::ensure_request_id_fresh(&access, node_did, "chosen")
            .await
            .is_err()
    );
    home.node.shutdown().await.expect("node shutdown");
}

/// The requests a call or a request caused are those filed in the session
/// they name.
#[nuclei::test]
async fn caused_requests_are_filed_in_the_session_they_name() {
    let home = AgentHome::start_with("filed-request-causes", no_lifecycle_plugins()).await;
    let own = ClaimedRequest::client_signed(&home, &home.binding)
        .ids("own", "own-session")
        .drive(Stage::Executing)
        .await;
    let other = OtherUser::enroll(&home).await;
    let mut docs = Vec::new();
    for named in ["elsewhere", "other-session"] {
        docs.push(
            other
                .files(
                    &home,
                    "other-session",
                    home.agent_did(),
                    json!({
                        "request_id": format!("caused-{named}"), "session_id": named,
                        "caused_by_parent_tool_call_doc_id": "call",
                        "caused_by_parent_request_doc_id": own.doc_id,
                    }),
                )
                .await,
        );
    }
    let access = &home.agent_access;
    let caused = requests_caused_by_calls(access, ["call"]).await.unwrap();
    let caused: Vec<_> = caused["call"]
        .iter()
        .map(|request| &request.request_doc_id)
        .collect();
    assert_eq!(caused, [&docs[1]]);

    let scope = gents_protocol::session::SessionScope {
        node_did: home.node_did().to_owned(),
        session_id: "own-session".to_owned(),
        requester_did: Some(home.user.did().to_owned()),
    };
    let sent = lineage(access, &scope).await.unwrap().sent;
    let sent: Vec<_> = sent
        .iter()
        .map(|link| link.scope.session_id.as_str())
        .collect();
    assert_eq!(sent, ["other-session"]);
    home.node.shutdown().await.expect("node shutdown");
}
