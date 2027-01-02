use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::test_support::scripted_backend::ScriptedBackend;
use gents_protocol::operations::session::{
    ClosedSession, RetentionPlanInput, SessionRemoval, SessionRemovalInput, SESSION_REMOVAL_PATH,
};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity as _};
use gents_store::test_support::grant_operator_user;

use crate::http::session_access::tests::serve_contract;

async fn finished_session(home: &AgentRuntimeHome, session_id: &str) {
    let owner = &home.home.user;
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        session_id,
        RequestScope::new(
            home.home.node_did(),
            owner.did(),
            &home.binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-01-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(owner.did()),
    );
    gents_session::request::lifecycle::client::reserve_client_targets(
        &home.home.user_access,
        &seed,
    )
    .await
    .map_err(|error| anyhow::anyhow!("{error}"))
    .unwrap();
    gents_session::session::close_session_with_access(
        &home.home.user_access,
        home.home.node_did(),
        session_id,
        Some(owner.did()),
    )
    .await
    .unwrap();
}

async fn sessions(access: &ConfigAccess) -> Vec<String> {
    let answer = access
        .execute("{ AgentSession { session_id } }")
        .await
        .unwrap();
    let mut ids: Vec<String> = answer["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["session_id"].as_str().unwrap().to_owned())
        .collect();
    ids.sort();
    ids
}

async fn document_id(access: &ConfigAccess, session_id: &str) -> String {
    let answer = access
        .execute(&format!(
            r#"{{ AgentSession(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
            gents_store::graphql::escape_graphql_string(session_id)
        ))
        .await
        .unwrap();
    answer["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[nuclei::test]
async fn the_administrator_removes_finished_sessions_through_the_running_node() {
    let backend = ScriptedBackend::start("default", vec![]).unwrap();
    let home = AgentRuntimeHome::start(
        "session-removal-http",
        None,
        backend.endpoint(),
        4,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;
    for session in ["removed", "stays"] {
        finished_session(&home, session).await;
    }
    let temp = tempfile::tempdir().unwrap();
    let outsider = KeyIdentity::load_or_create(temp.path().join("outsider.key"), None).unwrap();
    grant_operator_user(
        &home.home.store.node,
        home.home.store.node_identity.as_ref(),
        &outsider,
    )
    .await;

    let base = serve_contract(&home).await;
    let graphql = format!("{base}/api/v0/graphql");
    let url = format!("{base}{SESSION_REMOVAL_PATH}");
    let owner_endpoint = crate::test_support::user_endpoint(&graphql, &home.home.user);
    let outsider_endpoint = crate::test_support::user_endpoint(&graphql, &outsider);
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    let request = SessionRemovalInput {
        node_did: home.home.node_did().to_owned(),
        older_than_secs: 0,
        sessions: vec![ClosedSession {
            session_id: "removed".to_owned(),
            session_doc_id: document_id(&home.home.user_access, "removed").await,
            closing: None,
        }],
    };

    let refused = outsider_endpoint
        .authorize(client.post(&url).json(&request))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), net::http::StatusCode::FORBIDDEN);

    let still_open: SessionRemoval = gents_store::config_client::post_runtime_json(
        &owner_endpoint,
        SESSION_REMOVAL_PATH,
        &request,
        64 * 1024,
    )
    .await
    .unwrap();
    assert_eq!(still_open.kept, ["removed"]);
    assert!(still_open.removed.is_empty(), "{still_open:?}");
    assert_eq!(sessions(&home.home.user_access).await, ["removed", "stays"]);

    let plan = RetentionPlanInput {
        node_did: request.node_did.clone(),
        older_than_secs: 0,
        now: u64::try_from(chrono::Utc::now().timestamp()).unwrap(),
        include_kept: false,
    };
    let removal = gents_session::operations::removal::remove(
        &home.home.user_access,
        &owner_endpoint,
        &plan,
        &["removed".to_owned()],
    )
    .await
    .unwrap();
    assert_eq!(removal.removed, ["removed"]);
    assert!(removal.kept.is_empty(), "{removal:?}");
    assert_eq!(sessions(&home.home.user_access).await, ["stays"]);

    runtime.shutdown().await.unwrap();
}
