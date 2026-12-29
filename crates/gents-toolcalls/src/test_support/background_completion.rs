use gents_protocol::row::AgentRequest;
use gents_session::request::lifecycle::queue::{QueuePolicy, QueueSource, RequestQueue};
use gents_session::request::lifecycle::{ExecutionOrigin, RequestTerminalOutcome};
use gents_session::test_support::AgentHome;
use gents_store::identity::NodeIdentity;

pub fn background_hints(parent: &AgentRequest) -> RequestQueue {
    RequestQueue {
        delivery: Default::default(),
        position: None,
        source: QueueSource::BackgroundCompletion,
        policy: QueuePolicy::Coalesce,
        key: Some(format!("background_completion:{}", parent.session_id)),
        queued_after_request_id: Some(parent.request_id.clone()),
        interrupted_request_id: None,
        background_completion_wake_version: None,
    }
}

pub async fn desktop_owned_session(
    db: &AgentHome,
    session_id: &str,
) -> (
    gents_store::identity::KeyIdentity,
    gents_protocol::request_admission::AgentRequestCreate,
    AgentRequest,
    gents_session::request::streaming::DefraStreamWriter,
) {
    use gents_protocol::request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
    };
    let desktop =
        gents_store::identity::KeyIdentity::load_or_create(db.path().join("desktop.key"), None)
            .unwrap();
    gents_session::test_support::create_agent_owned_session(
        &db.agent_access,
        db.node_did(),
        session_id,
        Some(desktop.did()),
    )
    .await;
    let mut create = AgentRequestCreate::base(
        gents_protocol::request_admission::RequestPurpose::Normal,
        "desktop-parent",
        RequestScope::new(db.node_did(), desktop.did(), db.agent_did(), session_id),
        "run work",
        "interactive",
        "2030-01-01T00:00:00Z",
        AgentRequestAdmissionRecord::enrollment(
            desktop.did(),
            "enrollment",
            "digest",
            db.node_did(),
            1,
            "2099-01-01T00:00:00Z",
        ),
    );
    gents_session::request::admission::sign_agent_request_create(&desktop, &mut create)
        .await
        .unwrap();
    let desktop_mutation = create.graphql_mutation().unwrap();
    db.agent_access
        .transact_write("test.desktop_parent", |txn| {
            let desktop_mutation = &desktop_mutation;
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    txn.execute(
                        &gents_store::test_support::filed_rows_in_txn(txn, desktop_mutation).await,
                    )
                    .await?,
                )
            })
        })
        .await
        .unwrap();
    let parent = gents_session::request::binding::load_agent_request_with_access(
        &db.agent_access,
        "desktop-parent",
    )
    .await
    .unwrap()
    .unwrap();
    let writer = gents_session::request::streaming::DefraStreamWriter::new_managed(
        db.node.clone(),
        db.agent_identity.as_ref(),
        std::time::Duration::ZERO,
    )
    .unwrap();
    let mut parent_lifecycle =
        gents_session::request::lifecycle::RequestLifecycle::new_with_execution_binding(
            db.node.clone(),
            parent.clone(),
            60,
            ExecutionOrigin::Interactive,
            "backend-test",
        );
    parent_lifecycle
        .bind_managed_agent(db.agent_identity.as_ref())
        .unwrap();
    assert_eq!(
        parent_lifecycle.claim_with_identity().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    parent_lifecycle
        .begin_owned_execution(&writer)
        .await
        .unwrap();
    parent_lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Completed,
            gents_protocol::output::TerminalOutput::NoMessage,
            None,
        )
        .await
        .unwrap();
    (desktop, create, parent, writer)
}

pub fn admission_verifier(
    db: &AgentHome,
) -> gents_session::request::admission::AgentRequestAdmissionVerifier {
    let authority = gents_store::test_support::no_enrollment_authority();
    gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        db.node.clone(),
        db.node_identity.clone(),
        authority,
    )
}
