use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime};
use gents_inference::test_support::scripted_backend::ScriptedBackend;
use gents_protocol::operations::session::{
    SessionAccessInput, SessionAccessRole, SessionRef, SESSION_ACCESS_GRANT_PATH,
    SESSION_ACCESS_REVOKE_PATH,
};
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use gents_store::identity::{KeyIdentity, NodeIdentity as _};
use gents_store::local::document_acp::DocumentAcp;
use gents_store::test_support::grant_operator_user;

use crate::http::router::{
    empty_activation_state, runtime_contract_router, EnrollmentHandles, RouterIdentity,
    RuntimeActivation, ToolSurface,
};

async fn session_visible(access: &ConfigAccess, session_doc: &str) -> bool {
    let query = format!(
        r#"{{ AgentSession(filter: {{_docID: {{_eq: "{}"}}}}) {{ _docID }} }}"#,
        gents_store::graphql::escape_graphql_string(session_doc)
    );
    access.execute(&query).await.unwrap()["data"]["AgentSession"]
        .as_array()
        .unwrap()
        .len()
        == 1
}

/// Serves the runtime's own routes over `home` and returns the server's base URL.
pub(in crate::http) async fn serve_contract(home: &AgentRuntimeHome) -> String {
    let (activation_runtime, activation_observation) = empty_activation_state();
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let graphql = format!("http://{addr}/api/v0/graphql");
    let routers = runtime_contract_router(
        RouterIdentity {
            advertised_graphql: None,
            graphql: graphql.clone(),
            p2p_graphql: GraphqlEndpoint::anonymous(graphql.clone()),
            node_name: "session-access-http".into(),
            node_did: home.home.node_did().to_owned(),
            node_identity: Some(home.home.store.node_identity.clone()),
            document_acp: DocumentAcp::Local,
        },
        ToolSurface {
            tool_ceiling: "readwrite".into(),
            tool_root: Ok(None),
            cli_tools: Vec::new(),
            home: None,
            store_dir: None,
            mcp: None,
        },
        EnrollmentHandles {
            offer_issuer: crate::http::enrollment::empty_issuer_handle(),
            decisions: crate::http::enrollment::empty_decision_service_handle(),
            p2p_admission: None,
        },
        RuntimeActivation {
            runtime: activation_runtime,
            observation: activation_observation,
            replicated_schema: Default::default(),
            serve_lifecycle: Default::default(),
        },
        None,
        16,
    );
    assert!(routers
        .scrape_state
        .observation_node
        .set(home.home.store.node.clone())
        .is_ok());
    let app = routers.contract;
    nuclei::spawn(async move {
        gents_store::http_server::serve_router(listener, app)
            .await
            .unwrap();
    })
    .detach();
    format!("http://{addr}")
}

#[nuclei::test]
async fn session_access_http_routes_validate_authorize_grant_and_revoke() {
    let backend = ScriptedBackend::start("default", vec![]).unwrap();
    let home = AgentRuntimeHome::start(
        "session-access-http-routes",
        None,
        backend.endpoint(),
        4,
        gents_inference::backends::registry::HEALTHY_PROBE_STATUS,
    )
    .await;
    let runtime = BootedRuntime::boot(&home, DocumentRuntimeOptions::default()).await;

    let session_id = "http-session-access";
    let seed = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "http-session-access-seed",
        RequestScope::new(
            home.home.node_did(),
            home.home.user.did(),
            &home.binding.agent_did,
            session_id,
        ),
        "seed",
        "interactive",
        "2026-12-01T00:00:00Z",
        AgentRequestAdmissionRecord::client(home.home.user.did()),
    );
    let (session_doc, _agent_doc) =
        gents_session::request::lifecycle::client::reserve_client_targets(
            &home.home.user_access,
            &seed,
        )
        .await
        .map_err(|error| anyhow::anyhow!("{error}"))
        .unwrap();

    let temp = tempfile::tempdir().unwrap();
    let grantee = KeyIdentity::load_or_create(temp.path().join("grantee.key"), None).unwrap();
    let outsider = KeyIdentity::load_or_create(temp.path().join("outsider.key"), None).unwrap();
    for identity in [&grantee, &outsider] {
        grant_operator_user(
            &home.home.store.node,
            home.home.store.node_identity.as_ref(),
            identity,
        )
        .await;
    }

    let base = serve_contract(&home).await;
    let graphql = format!("{base}/api/v0/graphql");

    let reference = SessionRef {
        node_did: home.home.node_did().to_owned(),
        session_id: session_id.to_owned(),
        requester_did: Some(home.home.user.did().to_owned()),
    };
    let owner_endpoint = crate::test_support::user_endpoint(&graphql, &home.home.user);
    let outsider_endpoint = crate::test_support::user_endpoint(&graphql, &outsider);
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    let grant_url = format!("{base}{SESSION_ACCESS_GRANT_PATH}");
    let revoke_url = format!("{base}{SESSION_ACCESS_REVOKE_PATH}");

    let invalid_input = SessionAccessInput {
        session: reference.clone(),
        subject_did: "not-a-did".to_owned(),
        role: SessionAccessRole::Replier,
    };
    for url in [&grant_url, &revoke_url] {
        let response = owner_endpoint
            .authorize(client.post(url).json(&invalid_input))
            .unwrap()
            .send()
            .await
            .unwrap();
        assert_eq!(
            response.status(),
            net::http::StatusCode::BAD_REQUEST,
            "{url}"
        );
    }

    let valid_input = SessionAccessInput {
        session: reference.clone(),
        subject_did: grantee.did().to_owned(),
        role: SessionAccessRole::Replier,
    };
    let hidden = outsider_endpoint
        .authorize(client.post(&grant_url).json(&valid_input))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(hidden.status(), net::http::StatusCode::NOT_FOUND);

    let grantee_access = home.home.store.client_access(&grantee);
    assert!(!session_visible(&grantee_access, &session_doc).await);

    let owner_access = ConfigAccess::Graphql(owner_endpoint);
    let granted = gents_session::operations::session_access::grant(&owner_access, &valid_input)
        .await
        .unwrap();
    assert!(granted.keeps_read);
    assert!(granted.keeps_reply);
    assert_eq!(granted.grant.session_doc_id, session_doc);
    assert!(session_visible(&grantee_access, &session_doc).await);

    let grantee_endpoint = crate::test_support::user_endpoint(&graphql, &grantee);
    let forbidden = grantee_endpoint
        .authorize(client.post(&grant_url).json(&SessionAccessInput {
            session: reference.clone(),
            subject_did: outsider.did().to_owned(),
            role: SessionAccessRole::Reader,
        }))
        .unwrap()
        .send()
        .await
        .unwrap();
    assert_eq!(forbidden.status(), net::http::StatusCode::FORBIDDEN);

    let revoked = gents_session::operations::session_access::revoke(&owner_access, &valid_input)
        .await
        .unwrap();
    assert!(!revoked.kept_read);
    assert!(!revoked.kept_reply);
    assert!(!session_visible(&grantee_access, &session_doc).await);

    runtime.shutdown().await.unwrap();
}
