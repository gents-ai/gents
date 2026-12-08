//! `agent sessions` rows name each session's latest request, not only the
//! running one: queued, running, finished and newly queued again, with side
//! requests (non-`normal` purpose) never reported.

use gents_documents::AgentToolConfig;
use gents_protocol::request_lifecycle::SessionMessageCause;
use gents_protocol::row::AgentRequest;
use gents_protocol::tool_call::AwaitMode;
use gents_session::session::message::*;
use gents_toolcalls::call::lifecycle::admission_fixture::{
    materialize_session, owner, publish_accepted_on_claimed_request,
    published_session_message_with_owner, set_state, signer, AcceptedFixtureCall,
    PublishedAdmissionOptions,
};
use serde_json::{json, Value};
use std::sync::Arc;

fn options(name: &str) -> PublishedAdmissionOptions {
    PublishedAdmissionOptions {
        name: name.to_owned(),
        real_identity: true,
        await_mode: AwaitMode::Background,
        composition: gents_session::test_support::no_lifecycle_plugins(),
        ..Default::default()
    }
}

async fn listed_row(
    node: &Arc<defra_node::Node>,
    caller: &AgentRequest,
    tools: &AgentToolConfig,
    session_id: &str,
) -> Value {
    let listed = agent_session_list(node, caller, tools, &AgentSessionListArgs::default())
        .await
        .unwrap();
    listed["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["session_id"] == session_id)
        .unwrap_or_else(|| panic!("{session_id} is listed: {listed}"))
        .clone()
}

/// The row, `agent read`'s default view and the shared loader name the same
/// request; returns the row.
async fn agreed_row(
    node: &Arc<defra_node::Node>,
    caller: &AgentRequest,
    tools: &AgentToolConfig,
    child: &AgentRequest,
    expected_id: &str,
    expected_state: &str,
) -> Value {
    let row = listed_row(node, caller, tools, &child.session_id).await;
    assert_eq!(row["latest_request_id"], expected_id, "{row}");
    assert_eq!(row["latest_request_state"], expected_state, "{row}");
    let read = agent_session_read(
        node,
        &NoSessionMessageGoals,
        caller,
        tools,
        &AgentSessionReadArgs {
            session_id: child.session_id.clone(),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(read["request"]["request_id"], expected_id, "{read}");
    assert_eq!(read["request"]["lifecycle_state"], expected_state, "{read}");
    let loaded = gents_session::session::load_latest_request(
        &gents_store::config_client::ConfigAccess::local_as(
            node.clone(),
            identity::Did::new(caller.agent_did.as_str()).unwrap(),
        ),
        &child.node_did,
        &child.session_id,
        Some(child.requester_did.as_deref()),
    )
    .await
    .unwrap()
    .expect("the child has a latest request");
    assert_eq!(loaded.observed.request_id, expected_id);
    row
}

#[tokio::test]
async fn listed_session_names_its_latest_request_while_queued_running_finished_and_queued_again() {
    let (message, mut caller_owner) =
        published_session_message_with_owner(options("session-list-latest-request"))
            .await
            .unwrap();
    let caller = caller_owner.request().clone();
    let node = message.admission.node.clone();
    let child = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &owner(&message),
        &message.caused_request_doc_id,
    )
    .await
    .unwrap()
    .unwrap();
    materialize_session(&owner(&message), &child).await;
    let tools = AgentToolConfig {
        enabled: true,
        targets: Vec::new(),
    };

    // Right after the child is started, before anything claims its request.
    let row = agreed_row(
        &node,
        &caller,
        &tools,
        &child,
        &message.caused_request_id,
        "pending",
    )
    .await;
    assert_eq!(row["status"], "idle", "{row}");
    assert_eq!(row["request_id"], Value::Null, "{row}");
    assert_eq!(row["lifecycle_state"], Value::Null, "{row}");

    set_state(&owner(&message), &child.doc_id, "claimed").await;
    let row = agreed_row(
        &node,
        &caller,
        &tools,
        &child,
        &message.caused_request_id,
        "claimed",
    )
    .await;
    assert_eq!(row["status"], "busy", "{row}");
    assert_eq!(row["request_id"], message.caused_request_id, "{row}");
    assert_eq!(row["lifecycle_state"], "claimed", "{row}");

    // Idle again, its latest request finished.
    set_state(&owner(&message), &child.doc_id, "completed").await;
    let row = agreed_row(
        &node,
        &caller,
        &tools,
        &child,
        &message.caused_request_id,
        "completed",
    )
    .await;
    assert_eq!(row["status"], "idle", "{row}");
    assert_eq!(row["request_id"], Value::Null, "{row}");
    assert_eq!(row["lifecycle_state"], Value::Null, "{row}");

    // A message to the idle child is listed at once, before it is claimed.
    let mut send_call = publish_accepted_on_claimed_request(
        node.clone(),
        &mut caller_owner,
        &caller.node_did,
        AcceptedFixtureCall {
            turn: 1,
            tool_name: gents_protocol::tool_names::AGENT_TOOL_NAME,
            tool_call_id: "message-idle-child",
            arguments: json!({"argv": ["message", child.session_id], "options": {"message": "one more"}}),
            await_mode: AwaitMode::Background,
            start_running: false,
        },
    )
    .await
    .unwrap();
    let cause = SessionMessageCause {
        caller_node_did: caller.node_did.clone(),
        caller_agent_did: caller.agent_did.clone(),
        caller_session_id: caller.session_id.clone(),
        caller_requester_did: caller.requester_did.clone(),
        caller_request_id: caller.request_id.clone(),
        caller_request_doc_id: caller.doc_id.clone(),
        caller_hop: caller.request_hop,
        tool_call_id: send_call.tool_call_id().to_owned(),
        tool_call_doc_id: send_call.doc_id().unwrap().to_owned(),
        correlation: None,
    };
    let target = resolve_send_target(
        &node,
        &caller.node_did,
        &caller.agent_did,
        &tools,
        &child.session_id,
    )
    .await
    .unwrap()
    .expect("the idle child is messageable");
    let message_plan = plan(
        &node,
        &NoSessionMessageGoals,
        &cause,
        &target,
        MessageContent {
            rendered: RenderedBody {
                content: "one more".to_owned(),
                goal: None,
            },
            title: None,
        },
        false,
        &signer(&message),
    )
    .await
    .unwrap()
    .unwrap();
    let receipt = commit(
        &node,
        &NoSessionMessageGoals,
        &cause,
        &mut send_call,
        message_plan,
        true,
    )
    .await
    .unwrap();
    assert_eq!(receipt.session_id, child.session_id);
    assert_ne!(receipt.request_id, message.caused_request_id);
    let row = agreed_row(
        &node,
        &caller,
        &tools,
        &child,
        &receipt.request_id,
        "pending",
    )
    .await;
    assert_eq!(row["status"], "idle", "{row}");
    assert_eq!(row["request_id"], Value::Null, "{row}");
    assert_eq!(row["lifecycle_state"], Value::Null, "{row}");

    // A side request in a later second is newer by every ordering key, but
    // its purpose is not `normal`, so it is never the latest request.
    let queued = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &owner(&message),
        &receipt.request_doc_id,
    )
    .await
    .unwrap()
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
    let side = gents_session::request::lifecycle::materialize::write_pending_auxiliary_request(
        &node,
        &queued,
        gents_protocol::request_admission::RequestPurpose::TitleAudit,
        "Name this conversation".to_owned(),
        None,
        &signer(&message),
    )
    .await
    .unwrap();
    assert_eq!(side.session_id, child.session_id);
    assert!(
        chrono::DateTime::parse_from_rfc3339(&side.created_at).unwrap()
            > chrono::DateTime::parse_from_rfc3339(&queued.created_at).unwrap(),
        "the side request is in a later second"
    );
    let visible = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(caller.agent_did.as_str()).unwrap(),
    )
    .execute(&format!(
        r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ purpose }} }}"#,
        gents_store::graphql::escape_graphql_string(&side.request_id)
    ))
    .await
    .unwrap();
    assert_eq!(
        visible["data"]["AgentRequest"][0]["purpose"], "title-audit",
        "the lister can see the side request: {visible}"
    );
    agreed_row(
        &node,
        &caller,
        &tools,
        &child,
        &receipt.request_id,
        "pending",
    )
    .await;

    drop(caller_owner);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

#[tokio::test]
async fn listed_sessions_without_local_requests_have_no_latest_request() {
    let (message, caller_owner) =
        published_session_message_with_owner(options("session-list-no-latest-request"))
            .await
            .unwrap();
    let caller = caller_owner.request().clone();
    let node = message.admission.node.clone();
    let child = gents_session::request::binding::load_agent_request_by_doc_id_with_access(
        &owner(&message),
        &message.caused_request_doc_id,
    )
    .await
    .unwrap()
    .unwrap();
    let remote_node = "did:key:remote-runtime";
    let tools = AgentToolConfig {
        enabled: true,
        targets: vec![gents_documents::AgentTargetDocument {
            target_id: "remote-worker".to_owned(),
            node_did: caller.node_did.clone(),
            target_node_did: remote_node.to_owned(),
            agent_did: child.agent_did.clone(),
            name: "remote-worker".to_owned(),
            description: None,
            tags: Vec::new(),
        }],
    };
    // A same-node session nobody has sent a request to yet, and a session on
    // another runtime whose requests this node does not hold.
    let mut empty = child.clone();
    empty.session_id = "session-without-requests".to_owned();
    empty.requester_did = Some(caller.agent_did.clone());
    empty.caused_by_parent_request_doc_id = None;
    materialize_session(&owner(&message), &empty).await;
    let mut remote = child.clone();
    remote.session_id = "remote-session".to_owned();
    remote.node_did = remote_node.to_owned();
    remote.requester_did = Some(caller.agent_did.clone());
    remote.caused_by_parent_request_doc_id = Some(caller.doc_id.clone());
    materialize_session(&owner(&message), &remote).await;

    for session_id in ["session-without-requests", "remote-session"] {
        let row = listed_row(&node, &caller, &tools, session_id).await;
        assert_eq!(row["status"], "idle", "{row}");
        assert_eq!(row["request_id"], Value::Null, "{row}");
        assert!(
            row.get("latest_request_id") == Some(&Value::Null)
                && row.get("latest_request_state") == Some(&Value::Null),
            "both latest fields are present and null: {row}"
        );
    }
    let remote_row = listed_row(&node, &caller, &tools, "remote-session").await;
    assert_eq!(remote_row["node_did"], remote_node);

    drop(caller_owner);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}
