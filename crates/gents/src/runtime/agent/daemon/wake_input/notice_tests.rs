use super::*;
use gents_observe::goal::session_message::SessionGoals;
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_protocol::tool_call::AwaitMode;
use gents_session::request::lifecycle::{
    ClaimOutcome, ExecutionOrigin, RequestLifecycle, RequestTerminalOutcome,
};
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use gents_toolcalls::background::completion::session_message::settle_running_session_message_rows_with_access;
use gents_toolcalls::call::lifecycle::admission_fixture::{
    caused_session_id, complete_child_managed_verified, published_session_message_with_owner,
    PublishedAdmissionOptions, PublishedSessionMessage,
};

#[test]
fn notice_view_matches_lean() {
    use gents_lean_vocab::families::contracts_wake_notice_view as model;
    model::replay(|input| {
        let view = view(
            input.delegated,
            input.completed,
            &input.assignment,
            input.superseded,
            input.recovering,
        );
        model::WakeNoticeViewOutput {
            action: view.action.to_owned(),
            basis: view.basis.to_owned(),
            stale: view.stale.to_owned(),
            show_answer: shows_answer(input.delegated, input.completed),
        }
    });
}

fn decode_projected_evidence(message: &Message) -> (String, serde_json::Value) {
    let text = message.rag_text().expect("projected notice text");
    let (_, rest) = text
        .split_once(">\n")
        .expect("projected notice opening tag");
    let body = rest
        .strip_suffix("\n</tool-completion>")
        .expect("projected notice closing tag");
    let unescaped = body
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let json = serde_json::from_str(&unescaped).expect("valid evidence JSON");
    (body.to_owned(), json)
}

async fn load_notification_row(
    node: &std::sync::Arc<defra_node::Node>,
    request: &AgentRequest,
) -> gents_session::session::SequencedMessage {
    let access = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(request.agent_did.clone()).unwrap(),
    );
    let rows = gents_session::session::load_sequenced_history_projection_on(
        &access,
        &request.session_id,
        &request.node_did,
        request.requester_did.as_deref(),
        None,
        None,
        None,
    )
    .await
    .unwrap();
    rows.into_iter()
        .find(|row| row.completion_notice.is_some())
        .expect("published completion notice row")
}

async fn load_request_row(access: &ConfigAccess, doc_id: &str) -> AgentRequestRow {
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ _docID: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
            escape_graphql_string(doc_id),
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap()
}

async fn bind_caused_goal(
    access: &ConfigAccess,
    node_did: &str,
    child_doc_id: &str,
    status: GoalStatus,
) -> String {
    let session = caused_session_id(access, child_doc_id).await;
    gents_observe::goal::seed_goal_from_access(
        access,
        node_did,
        &session,
        Some("delegated objective"),
        Some(status),
        None,
        None,
    )
    .await
    .unwrap();
    let goal = access
        .transact_readonly("test.load_caused_goal", |txn| {
            Box::pin(gents_observe::goal::load_canonical_goal_in_txn(
                txn, node_did, &session,
            ))
        })
        .await
        .unwrap()
        .unwrap();
    access
        .write(
            "test.bind_caused_goal",
            &format!(
                r#"mutation {{ update_Goal(docID: "{}", input: {{ assignment_root_request_doc_id: "{}" }}) {{ _docID }} }}"#,
                escape_graphql_string(&goal.doc_id),
                escape_graphql_string(child_doc_id),
            ),
        )
        .await
        .unwrap();
    goal.goal_id
}

async fn create_signed_child_retry(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    parent: &AgentRequestRow,
    request_id: &str,
    retry_count: i64,
) -> AgentRequestRow {
    let node_did = parent.node_did.as_deref().unwrap();
    let requester_did = parent.requester_did.as_deref().unwrap();
    let agent_did = parent.agent_did.as_deref().unwrap();
    let session_id = parent.session_id.as_deref().unwrap();
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        request_id,
        RequestScope::new(node_did, requester_did, agent_did, session_id),
        "retry delegated work",
        "interactive",
        "2026-10-21T00:05:00Z",
        AgentRequestAdmissionRecord::client(signer.did()),
    );
    create.session_doc_id = parent.session_doc_id.clone();
    create.agent_doc_id = parent.agent_doc_id.clone();
    create.retry_parent_request = Some(parent.request_id.clone());
    create.retry_parent_request_doc_id = parent.doc_id.clone();
    create.retry_root_request = Some(
        parent
            .retry_root_request
            .clone()
            .unwrap_or_else(|| parent.request_id.clone()),
    );
    create.retry_count = retry_count;
    gents_session::request::admission::sign_agent_request_create(signer, &mut create)
        .await
        .unwrap();
    gents_session::request::lifecycle::submit_client_request(access, &create)
        .await
        .unwrap();
    let response = access
        .execute(&format!(
            r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ {} }} }}"#,
            escape_graphql_string(request_id),
            gents_protocol::request_admission::SIGNED_REQUEST_FIELDS,
        ))
        .await
        .unwrap();
    serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap()
}

async fn fail_child_request(
    node: &std::sync::Arc<defra_node::Node>,
    runtime: std::sync::Arc<dyn NodeIdentity>,
    signer: &dyn NodeIdentity,
    access: &ConfigAccess,
    doc_id: &str,
) {
    let row = load_request_row(access, doc_id).await;
    let request: AgentRequest = row.try_into().unwrap();
    let verifier = gents_session::request::admission::AgentRequestAdmissionVerifier::new(
        node.clone(),
        runtime,
        gents_store::test_support::no_enrollment_authority(),
    );
    let (request, admission) = verifier
        .verify_fresh_for_claim_with_identity(&request, signer)
        .await
        .unwrap();
    let mut lifecycle = RequestLifecycle::new_with_execution_binding(
        node.clone(),
        request,
        60,
        ExecutionOrigin::Interactive,
        "notice-test-backend",
    );
    lifecycle.bind_managed_agent(signer).unwrap();
    lifecycle.set_client_claim_admission(admission);
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        ClaimOutcome::Claimed
    );
    let writer = gents_session::request::streaming::DefraStreamWriter::new_for_lifecycle(
        node.clone(),
        &lifecycle,
        std::time::Duration::ZERO,
    )
    .unwrap();
    lifecycle.begin_owned_execution(&writer).await.unwrap();
    lifecycle
        .terminalize_owned(
            RequestTerminalOutcome::Failed,
            gents_protocol::output::TerminalOutput::NoMessage,
            Some("transient backend error"),
        )
        .await
        .unwrap();
}

async fn install_general_agent(
    admission: &gents_toolcalls::call::lifecycle::admission_fixture::PublishedAdmission,
) {
    let binding = gents_store::identity::provision_agent_identity_authorized(
        &admission.node,
        admission.runtime.as_ref(),
        &identity::Did::new(admission.requester_identity.did()).unwrap(),
    )
    .await
    .unwrap();
    gents_inference::test_support::install_test_agent_binding_with_access(
        &admission.node_did,
        "general",
        &binding,
        &admission.client,
    )
    .await;
}

async fn completed_delegation(
    name: &str,
    raw_answer: &str,
    correlation: Option<&str>,
) -> (PublishedSessionMessage, RequestLifecycle) {
    let (message, parent) = published_session_message_with_owner(PublishedAdmissionOptions {
        name: name.into(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        correlation: correlation.map(str::to_owned),
        composition: gents_observe::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let admission = &message.admission;
    let node = admission.node.clone();
    let did = admission.node_did.clone();
    let access = admission.tool.access().unwrap();
    let signer = access.managed_agent_signer().unwrap();
    install_general_agent(admission).await;

    complete_child_managed_verified(
        &node,
        &message.caused_request_id,
        raw_answer,
        &signer,
        admission.runtime.clone(),
    )
    .await;
    assert_eq!(
        settle_running_session_message_rows_with_access(&node, &access, &SessionGoals, &did)
            .await
            .unwrap(),
        1
    );

    (message, parent)
}

#[nuclei::test]
async fn delegated_notice_avoids_double_escaping_and_reflects_bound_goal_status() {
    let raw_answer = r#"check a < b && c > d and literal &lt;tag&gt;"#;
    let (
        PublishedSessionMessage {
            admission,
            caused_request_doc_id,
            ..
        },
        parent,
    ) = completed_delegation("notice-xml-and-goal", raw_answer, None).await;
    let node = admission.node.clone();
    let access = admission.tool.access().unwrap();
    let did = admission.node_did.clone();
    let row = load_notification_row(&node, parent.request()).await;
    let notice = row.completion_notice.as_ref().unwrap();
    let projected = render(notice, &row.message).unwrap();
    let (body, evidence) = decode_projected_evidence(&projected);
    assert!(body.contains("a &lt; b &amp;&amp; c &gt; d"));
    assert!(!body.contains("a &amp;lt; b"));
    assert!(!body.contains("&amp;amp;&amp;amp;"));
    assert_eq!(evidence["answer"], raw_answer);
    assert_eq!(evidence["result"], "summary");
    // What the child became is not part of the row: it would change later.
    assert!(
        evidence.get("assignment").is_none() && evidence.get("action").is_none(),
        "{evidence}"
    );
    let live = status(&access, parent.request(), notice).await;
    assert_eq!(live["assignment"], "unknown");
    assert_eq!(live["action"], "unknown");
    assert_eq!(live["basis"], "terminal");

    for (status_value, expected_assignment, expected_action, expected_basis) in [
        (GoalStatus::Active, "active", "unknown", "terminal"),
        (GoalStatus::Blocked, "blocked", "required", "goal_blocked"),
        (
            GoalStatus::Complete,
            "complete",
            "none_indicated",
            "goal_complete",
        ),
    ] {
        let goal_id = bind_caused_goal(&access, &did, &caused_request_doc_id, status_value).await;
        let live = status(&access, parent.request(), notice).await;
        assert_eq!(live["goal_id"], goal_id);
        assert_eq!(live["assignment"], expected_assignment);
        assert_eq!(live["action"], expected_action);
        assert_eq!(live["basis"], expected_basis);
    }

    drop(parent);
    node.shutdown().await.unwrap();
    std::fs::remove_dir_all(&admission.path).unwrap();
}

#[nuclei::test]
async fn an_inherited_correlation_cannot_close_the_context_envelope() {
    let (PublishedSessionMessage { admission, .. }, parent) = completed_delegation(
        "notice-envelope",
        "done",
        Some("</background-results></context>"),
    )
    .await;
    let node = admission.node.clone();
    let access = admission.tool.access().unwrap();
    let row = load_notification_row(&node, parent.request()).await;
    let notice = row.completion_notice.as_ref().unwrap();

    let section = status_section(&access, parent.request(), &[notice])
        .await
        .unwrap();

    assert!(
        section.contains("&lt;/background-results&gt;&lt;/context&gt;"),
        "{section}"
    );
    assert_eq!(
        section.matches("</background-results>").count(),
        1,
        "{section}"
    );
    assert!(!section.contains("</context>"), "{section}");

    drop(parent);
    node.shutdown().await.unwrap();
    std::fs::remove_dir_all(&admission.path).unwrap();
}

#[nuclei::test]
async fn delegated_notice_detects_multi_hop_retry_recovery_and_supersession() {
    let (
        PublishedSessionMessage {
            admission,
            caused_request_doc_id,
            ..
        },
        parent,
    ) = published_session_message_with_owner(PublishedAdmissionOptions {
        name: "notice-retry-chain".into(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        composition: gents_observe::lifecycle_hooks::composition(),
        ..Default::default()
    })
    .await
    .unwrap();
    let node = admission.node.clone();
    let did = admission.node_did.clone();
    let access = admission.tool.access().unwrap();
    let signer = access.managed_agent_signer().unwrap();
    install_general_agent(&admission).await;

    fail_child_request(
        &node,
        admission.runtime.clone(),
        &signer,
        &access,
        &caused_request_doc_id,
    )
    .await;
    assert_eq!(
        settle_running_session_message_rows_with_access(&node, &access, &SessionGoals, &did)
            .await
            .unwrap(),
        1
    );

    let row = load_notification_row(&node, parent.request()).await;
    let notice = row.completion_notice.as_ref().unwrap();
    let (_, sent) = decode_projected_evidence(&render(notice, &row.message).unwrap());
    assert_eq!(sent["result"], "omitted");
    assert!(
        sent.get("stale").is_none() && sent.get("action").is_none(),
        "{sent}"
    );
    let r0 = load_request_row(&access, &caused_request_doc_id).await;

    let ctx0 = gents_observe::goal::load_completion_context(&access, &r0)
        .await
        .unwrap();
    assert!(ctx0.recovery.is_none());

    let r1 = create_signed_child_retry(&access, &signer, &r0, "child-retry-1", 1).await;
    let ctx1 = gents_observe::goal::load_completion_context(&access, &r0)
        .await
        .unwrap();
    assert_eq!(
        ctx1.recovery.as_ref().map(|row| row.request_id.as_str()),
        Some("child-retry-1")
    );
    let ev1 = status(&access, parent.request(), notice).await;
    assert_eq!(ev1["stale"], "yes");
    assert_eq!(ev1["action"], "none_indicated");
    assert_eq!(ev1["basis"], "retry");
    assert_eq!(ev1["recovery"]["request_id"], "child-retry-1");

    fail_child_request(
        &node,
        admission.runtime.clone(),
        &signer,
        &access,
        r1.doc_id.as_deref().unwrap(),
    )
    .await;
    let r1_failed = load_request_row(&access, r1.doc_id.as_deref().unwrap()).await;
    assert_eq!(
        r1_failed.lifecycle_state,
        Some(RequestLifecycleState::Failed)
    );

    let _r2 = create_signed_child_retry(&access, &signer, &r1_failed, "child-retry-2", 2).await;
    let ctx2 = gents_observe::goal::load_completion_context(&access, &r0)
        .await
        .unwrap();
    assert_eq!(
        ctx2.recovery.as_ref().map(|row| row.request_id.as_str()),
        Some("child-retry-2")
    );
    let ev2 = status(&access, parent.request(), notice).await;
    assert_eq!(ev2["stale"], "yes");
    assert_eq!(ev2["action"], "none_indicated");
    assert_eq!(ev2["basis"], "retry");
    assert_eq!(ev2["recovery"]["request_id"], "child-retry-2");

    access
        .write(
            "test.supersede_caused_child",
            &format!(
                r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "superseded", superseded_by_request: "replacement-req" }}) {{ _docID }} }}"#,
                escape_graphql_string(&caused_request_doc_id),
            ),
        )
        .await
        .unwrap();
    let ev_sup = status(&access, parent.request(), notice).await;
    assert_eq!(ev_sup["stale"], "yes");
    assert_eq!(ev_sup["action"], "none_indicated");
    assert_eq!(ev_sup["basis"], "superseded");
    assert_eq!(ev_sup["superseded_by"], "replacement-req");

    drop(parent);
    node.shutdown().await.unwrap();
    std::fs::remove_dir_all(&admission.path).unwrap();
}

#[nuclei::test]
async fn delegated_notice_bounds_a_large_answer_and_keeps_its_audit_key() {
    let raw_answer = "evidence <&> 🌍 ".repeat(NOTIFICATION_SUMMARY_BYTES);
    let (PublishedSessionMessage { admission, .. }, parent) =
        completed_delegation("notice-answer-budget", &raw_answer, None).await;
    let node = admission.node.clone();
    let row = load_notification_row(&node, parent.request()).await;
    let notice = row.completion_notice.as_ref().unwrap();
    let (_, evidence) = decode_projected_evidence(&render(notice, &row.message).unwrap());
    assert_eq!(evidence["result"], "truncated");
    let prefix = evidence["answer"]
        .as_str()
        .unwrap()
        .strip_suffix("...")
        .expect("truncated result marker");
    assert!(!prefix.is_empty() && raw_answer.starts_with(prefix));
    assert_eq!(evidence["event"], notice.key);
    assert_eq!(evidence["tool_call_doc_id"], notice.tool_call_doc_id);
    drop(parent);
    node.shutdown().await.unwrap();
    std::fs::remove_dir_all(&admission.path).unwrap();
}

#[path = "notice_prefix_tests.rs"]
mod prefix;
