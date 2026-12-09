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

/// A title-audit side request of `parent`'s session, created exactly one second
/// after `parent`.
/// Built the same way as `write_pending_auxiliary_request`; keep the two in step.
async fn write_side_request_one_second_later(
    node: &Arc<defra_node::Node>,
    parent: &AgentRequest,
    signer: &gents_store::identity::ManagedAgentSigner,
) -> AgentRequest {
    use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
    use gents_session::request::lifecycle::materialize::{
        build_signed_request, ParentLink, RequestIdentity, RequestSigner, RequestSpec,
    };
    let created_at = (chrono::DateTime::parse_from_rfc3339(&parent.created_at).unwrap()
        + chrono::Duration::seconds(1))
    .with_timezone(&chrono::Utc)
    .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let identity = RequestIdentity {
        request_id: uuid::Uuid::new_v4().to_string(),
        node_did: parent.node_did.clone(),
        requester_did: Some(parent.agent_did.clone()),
        agent_did: parent.agent_did.clone(),
        session_id: parent.session_id.clone(),
        content: "Name this conversation".to_owned(),
        execution_origin: gents_session::request::lifecycle::ExecutionOrigin::Interactive,
        created_at,
    };
    let admission =
        AgentRequestAdmissionRecord::runtime_local_control(&parent.agent_did, &parent.request_id);
    let spec = RequestSpec {
        parent: Some(ParentLink {
            parent_request_id: parent.request_id.clone(),
            parent_request_doc_id: parent.doc_id.clone(),
            ..Default::default()
        }),
        ..RequestSpec::new(RequestPurpose::TitleAudit, identity, admission)
    };
    let create = build_signed_request(spec, RequestSigner::Identity(signer))
        .await
        .unwrap();
    let access = gents_store::config_client::ConfigAccess::local_with_agent_signer(
        node.clone(),
        identity::Did::new(parent.agent_did.clone()).unwrap(),
        signer.clone(),
    )
    .unwrap();
    access
        .transact_write("lifecycle.materialize_auxiliary", |txn| {
            let create = &create;
            Box::pin(async move {
                let doc =
                    gents_session::request::lifecycle::runtime_publication::publish(txn, create)
                        .await?;
                let response = txn
                    .execute(&format!(
                        "{{ AgentRequest(docIDs: [\"{}\"]) {{ {} }} }}",
                        gents_store::graphql::escape_graphql_string(&doc),
                        gents_protocol::row::AGENT_REQUEST_FIELDS,
                    ))
                    .await?;
                let rows: Vec<gents_protocol::row::AgentRequestRow> =
                    serde_json::from_value(response["data"]["AgentRequest"].clone())?;
                let [row] = rows.as_slice() else {
                    anyhow::bail!("side request publication omitted its request")
                };
                Ok(AgentRequest::try_from(row.clone())?)
            })
        })
        .await
        .unwrap()
}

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
    assert_eq!(
        row["latest_request_lifecycle_state"], expected_state,
        "{row}"
    );
    let read = agent_session_read(
        node,
        &NoSessionMessageGoals,
        caller,
        tools,
        &AgentSessionReadArgs {
            session_id: Some(child.session_id.clone()),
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

#[nuclei::test]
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
    let side = write_side_request_one_second_later(&node, &queued, &signer(&message)).await;
    assert_eq!(side.session_id, child.session_id);
    // Same node, session and requester as the normal request, so only the
    // purpose filter can skip it (not the requester scope).
    assert_eq!(side.node_did, queued.node_did);
    assert_eq!(
        side.requester_did, queued.requester_did,
        "the side request is in the lister's requester scope"
    );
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

    // The child's own listing shows its starter row, which never carries the
    // latest-request fields.
    let from_child = agent_session_list(
        &node,
        &child,
        &AgentToolConfig {
            enabled: true,
            targets: Vec::new(),
        },
        &AgentSessionListArgs::default(),
    )
    .await
    .unwrap();
    let starter = from_child["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["relationship"] == "started_you")
        .unwrap_or_else(|| panic!("the child lists its starter: {from_child}"))
        .clone();
    assert_eq!(starter["session_id"], caller.session_id, "{starter}");
    assert!(
        starter.get("latest_request_id").is_none()
            && starter.get("latest_request_lifecycle_state").is_none(),
        "the starter row has no latest-request fields: {starter}"
    );

    drop(caller_owner);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

/// The shared loader refuses two visible request rows with one `request_id`
/// in a session; the listing then shows that row's two latest fields as
/// `null` (unit-tested beside `latest_request_fields`). From this node such a
/// pair does not arise: the owned publication path refuses the reused id, and an unowned
/// raw row with that id is not visible to the lister, so the listing (and
/// `agent read`) still name the original request.
#[nuclei::test]
async fn a_reused_request_id_does_not_reach_the_listing() {
    let (message, caller_owner) =
        published_session_message_with_owner(options("session-list-duplicate-root"))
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

    let signer = signer(&message);
    let duplicate = |content: &str| {
        gents_protocol::request_admission::AgentRequestCreate::base(
            gents_protocol::request_admission::RequestPurpose::Normal,
            child.request_id.clone(),
            gents_protocol::request_admission::RequestScope::new(
                child.node_did.clone(),
                child
                    .requester_did
                    .clone()
                    .expect("the child has a requester"),
                child.agent_did.clone(),
                child.session_id.clone(),
            ),
            content,
            "interactive",
            chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            gents_protocol::request_admission::AgentRequestAdmissionRecord::local_self(
                gents_store::identity::NodeIdentity::did(&signer).to_string(),
            ),
        )
    };

    // The owned publication path refuses the reused id.
    let mut owned = duplicate("a second root with the same request id");
    gents_session::request::admission::sign_agent_request_create(&signer, &mut owned)
        .await
        .unwrap();
    let published: anyhow::Result<String> =
        gents_store::config_client::ConfigAccess::local_with_agent_signer(
            node.clone(),
            identity::Did::new(child.agent_did.as_str()).unwrap(),
            signer.clone(),
        )
        .unwrap()
        .transact_write("test.session_list.duplicate_root", |txn| {
            let owned = &owned;
            Box::pin(async move {
                Ok(
                    gents_session::request::lifecycle::runtime_publication::publish(txn, owned)
                        .await?,
                )
            })
        })
        .await;
    let refused = published.expect_err("a reused request id is refused");
    assert!(
        format!("{refused:#}").contains("is already held"),
        "{refused:#}"
    );

    // An unowned raw row with the same id is stored, but the lister cannot see it.
    let mut raw = duplicate("an unowned root with the same request id");
    gents_session::request::admission::sign_agent_request_create(&signer, &mut raw)
        .await
        .unwrap();
    let response = gents_store::config_client::ConfigAccess::write_local_response(
        &node,
        "test.session_list.duplicate_root_raw",
        &raw.graphql_mutation().unwrap(),
    )
    .await
    .unwrap();
    gents_store::graphql::ensure_no_errors(&response, "unowned duplicate root").unwrap();
    let by_id = format!(
        r#"{{ AgentRequest(filter: {{ request_id: {{ _eq: "{}" }} }}) {{ _docID }} }}"#,
        gents_store::graphql::escape_graphql_string(&child.request_id)
    );
    let stored = node.execute(&by_id).await;
    assert_eq!(
        stored.data.as_ref().unwrap()["AgentRequest"]
            .as_array()
            .map(Vec::len),
        Some(1),
        "the unowned row is stored: {:?}",
        stored.data
    );
    let seen = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(caller.agent_did.as_str()).unwrap(),
    )
    .execute(&by_id)
    .await
    .unwrap();
    assert_eq!(
        seen["data"]["AgentRequest"].as_array().map(Vec::len),
        Some(1),
        "the lister sees one row with this id: {seen}"
    );
    assert_ne!(
        seen["data"]["AgentRequest"][0]["_docID"],
        stored.data.as_ref().unwrap()["AgentRequest"][0]["_docID"],
        "and it is the original, not the unowned row"
    );

    agreed_row(&node, &caller, &tools, &child, &child.request_id, "pending").await;

    drop(caller_owner);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}

#[nuclei::test]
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
                && row.get("latest_request_lifecycle_state") == Some(&Value::Null),
            "both latest fields are present and null: {row}"
        );
    }
    let remote_row = listed_row(&node, &caller, &tools, "remote-session").await;
    assert_eq!(remote_row["node_did"], remote_node);

    drop(caller_owner);
    node.shutdown().await.expect("shut down test node");
    std::fs::remove_dir_all(&message.admission.path).unwrap();
}
