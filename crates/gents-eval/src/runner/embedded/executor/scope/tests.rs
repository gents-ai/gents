use std::collections::BTreeSet;
use std::time::Duration;

use gents_protocol::node_readiness::{
    AgentReadinessEntry, AgentReadinessState, AgentReadinessUnavailableReason,
    NodeReadinessProcessState, NodeReadinessSnapshot, NODE_READINESS_FORMAT_VERSION,
};
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::{created_doc_id, escape_graphql_string};
use gents_store::identity::NodeIdentity;
use gents_store::test_support::UNREACHED_DEADLINE;
use serde_json::json;

use super::*;
use crate::runner::cluster::NodeHandle;
use crate::runner::embedded::executor::close;
use crate::runner::embedded::executor::outcome::{
    failed_fires, failed_fires_of_trigger, FireFailure,
};
use crate::runner::embedded::executor::root_grants::grant_pending_root_readers_within;
use crate::runner::embedded::executor::settle::{request_counts, settle_trial, SettlingNode};
use crate::runner::embedded::executor::tests::configured_trial;
use crate::runner::embedded::executor::usage::{subject_usage, trial_charge, trial_rows};
use crate::runner::embedded::home::EmbeddedHome;
use crate::runner::embedded::live::LiveObserver;
use crate::test_support::doubles::StaticNodeControl;
use gents_store::config_client::GraphqlEndpoint;

async fn managed_agent_access(
    home: &EmbeddedHome,
    client: &ConfigAccess,
    agent_did: &str,
) -> ConfigAccess {
    let agents = client
        .execute("{ Agent { agent_did creation_nonce } }")
        .await
        .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding = serde_json::from_value(
        agents["data"]["Agent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent_did"] == agent_did)
            .unwrap()
            .clone(),
    )
    .unwrap();
    let identity =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(agent_did).unwrap(),
        identity.as_ref(),
    )
    .unwrap()
}

/// Creates the rows of `mutation` as the Agent `agent` acts for, filed under
/// the session they name.
async fn write_filed(
    agent: &ConfigAccess,
    label: &'static str,
    mutation: &str,
) -> serde_json::Value {
    let filed = gents_store::test_support::filed_rows_as(agent, mutation).await;
    agent.write(label, &filed).await.unwrap()
}

#[nuclei::test]
async fn foreign_executing_request_does_not_block_trial_settle() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, trial_agent) = configured_trial(dir.path(), "settle-isolation").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = escape_graphql_string(home.did());
    let trial_agent_escaped = escape_graphql_string(&trial_agent);
    let trial = managed_agent_access(&home, &access, &trial_agent).await;

    let stage_req = write_filed(&trial, "eval.test.settle.stage_req", &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "trial-stage", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "{trial_agent_escaped}", session_id: "trial-session", content: "stage", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:00Z" }}) {{ _docID }} }}"#
        )).await;
    let stage_doc = created_doc_id(&stage_req, "AgentRequest").unwrap();

    // Foreign executing request on the same home must not block this trial from settling.
    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.foreign_req", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "foreign-exec", purpose: "normal", node_did: "{node_did}", requester_did: "did:key:zForeignUser", agent_did: "did:key:zForeignAgent", session_id: "foreign-session", content: "foreign", execution_origin: "interactive", lifecycle_state: "processing", created_at: "2026-06-01T00:00:01Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();

    let mut scope = TrialScope::new(home.did(), "trial-session");
    scope.agent_dids.insert(trial_agent.clone());
    scope.stage_request_ids.insert("trial-stage".into());
    let handle = TrialScopeHandle::new(scope.clone());
    let node = static_node(home.did(), false);

    assert_eq!(request_counts(&access, &scope).await.unwrap(), (1, 0));
    assert!(
        settle_trial(
            &[settling(&node, &access, &handle)],
            Duration::ZERO,
            Some(UNREACHED_DEADLINE)
        )
        .await
        .unwrap(),
        "a foreign Executing request on the same home must not block trial settle"
    );

    // A delegated child request of THIS trial in Executing state MUST still block settling.
    let stage_doc_escaped = escape_graphql_string(&stage_doc);
    let child_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.child_req", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "trial-child", purpose: "normal", node_did: "{node_did}", requester_did: "{trial_agent_escaped}", agent_did: "did:key:zDelegatedClerk", session_id: "delegated-session", caused_by_parent_request_id: "trial-stage", caused_by_parent_request_doc_id: "{stage_doc_escaped}", content: "delegate", execution_origin: "interactive", lifecycle_state: "processing", created_at: "2026-06-01T00:00:02Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let child_doc = created_doc_id(&child_req, "AgentRequest").unwrap();
    assert_eq!(request_counts(&access, &scope).await.unwrap(), (2, 1));

    let quiet_peer = TrialScopeHandle::new(TrialScope::new(home.did(), "peer-session"));
    assert!(settle_trial(
        &[settling(&node, &access, &quiet_peer)],
        Duration::ZERO,
        Some(Duration::ZERO)
    )
    .await
    .unwrap());
    assert!(
        !settle_trial(
            &[
                settling(&node, &access, &quiet_peer),
                settling(&node, &access, &handle)
            ],
            Duration::ZERO,
            Some(Duration::ZERO)
        )
        .await
        .unwrap(),
        "nodes settle together: one node's running request keeps the cluster unsettled"
    );

    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.child_done",
        &format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "completed" }}) {{ _docID }} }}"#,
            escape_graphql_string(&child_doc)
        ),
    )
    .await
    .unwrap();
    assert_eq!(request_counts(&access, &scope).await.unwrap(), (2, 0));
    assert!(settle_trial(
        &[settling(&node, &access, &handle)],
        Duration::ZERO,
        Some(UNREACHED_DEADLINE)
    )
    .await
    .unwrap());
    close(home).await;
}

fn static_node(did: &str, stopped: bool) -> NodeHandle {
    let control = StaticNodeControl {
        node_did: did.to_owned(),
        stopped,
        ..Default::default()
    };
    NodeHandle::new(GraphqlEndpoint::anonymous(""), Box::new(control))
}

fn settling<'a>(
    node: &'a NodeHandle,
    access: &'a ConfigAccess,
    scope: &'a TrialScopeHandle,
) -> SettlingNode<'a> {
    SettlingNode {
        node,
        access,
        scope,
    }
}

#[nuclei::test]
async fn a_departed_peer_is_left_out_of_a_settle_and_an_unreadable_running_peer_fails_it() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, _trial_agent) = configured_trial(dir.path(), "settle-peers").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let stage_node = static_node(home.did(), false);
    let stage_scope = TrialScopeHandle::new(TrialScope::new(home.did(), "trial-session"));

    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let unreadable = ConfigAccess::Graphql(GraphqlEndpoint::anonymous(format!(
        "http://{closed}/api/v0/graphql"
    )));
    let peer_did = "did:key:zSettlePeer";
    let peer_scope = TrialScopeHandle::new(TrialScope::new(peer_did, "trial-session"));
    let stage = settling(&stage_node, &access, &stage_scope);

    let departed = static_node(peer_did, true);
    assert!(
        settle_trial(
            &[stage, settling(&departed, &unreadable, &peer_scope)],
            Duration::ZERO,
            None
        )
        .await
        .unwrap(),
        "a peer that stopped runs nothing and is no error"
    );

    let running = static_node(peer_did, false);
    let error = settle_trial(
        &[stage, settling(&running, &unreadable, &peer_scope)],
        Duration::ZERO,
        None,
    )
    .await
    .expect_err("a running peer that cannot be read is never settled");
    assert!(
        format!("{error:#}").starts_with(&format!(
            "reading the trial requests of running node {peer_did}"
        )),
        "{error:#}"
    );
    close(home).await;
}

#[nuclei::test]
async fn pending_request_for_disabled_or_deleted_agent_does_not_block_trial_settle() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, trial_agent) = configured_trial(dir.path(), "settle-orphan-pending").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = escape_graphql_string(home.did());
    let trial_agent_escaped = escape_graphql_string(&trial_agent);
    let trial = managed_agent_access(&home, &access, &trial_agent).await;

    // Completed stage request on the enabled trial agent.
    let stage_req = write_filed(&trial, "eval.test.settle.orphan.stage_req", &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "stage-done", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "{trial_agent_escaped}", session_id: "trial-session", content: "stage", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:00Z" }}) {{ _docID }} }}"#
        )).await;
    let stage_doc = created_doc_id(&stage_req, "AgentRequest").unwrap();
    let stage_doc_escaped = escape_graphql_string(&stage_doc);

    // Create a secondary `locum` Agent initially enabled, plus a pending request targeting it.
    let locum_did = "did:key:zLocumVet";
    let locum_agent_res = ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.locum_agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ node_did: "{node_did}", agent_did: "{locum_did}", inference_profile_id: "frozen-profile", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();
    let locum_agent_doc = created_doc_id(&locum_agent_res, "Agent").unwrap();

    let locum_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.locum_pending", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "locum-pending", purpose: "normal", node_did: "{node_did}", requester_did: "{trial_agent_escaped}", agent_did: "{locum_did}", session_id: "locum-session", caused_by_parent_request_id: "stage-done", caused_by_parent_request_doc_id: "{stage_doc_escaped}", content: "locum task", execution_origin: "interactive", lifecycle_state: "pending", created_at: "2026-06-01T00:00:01Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let locum_req_doc = created_doc_id(&locum_req, "AgentRequest").unwrap();

    let mut scope = TrialScope::new(home.did(), "trial-session");
    scope.agent_dids.insert(trial_agent.clone());
    scope.stage_request_ids.insert("stage-done".into());
    let handle = TrialScopeHandle::new(scope.clone());
    let node = static_node(home.did(), false);

    assert_eq!(request_counts(&access, &scope).await.unwrap(), (2, 1));
    assert!(
        !settle_trial(
            &[settling(&node, &access, &handle)],
            Duration::ZERO,
            Some(Duration::ZERO)
        )
        .await
        .unwrap(),
        "an enabled agent's pending request must keep blocking quiescence"
    );

    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.disable_locum",
        &format!(
            r#"mutation {{ update_Agent(docID: "{}", input: {{ enabled: false }}) {{ _docID }} }}"#,
            escape_graphql_string(&locum_agent_doc)
        ),
    )
    .await
    .unwrap();
    assert_eq!(request_counts(&access, &scope).await.unwrap(), (2, 0));
    assert!(
        settle_trial(
            &[settling(&node, &access, &handle)],
            Duration::ZERO,
            Some(UNREACHED_DEADLINE)
        )
        .await
        .unwrap(),
        "an unclaimed pending request for a disabled agent must not deadlock settle_trial"
    );

    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.missing_pending", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "deleted-pending", purpose: "normal", node_did: "{node_did}", requester_did: "{trial_agent_escaped}", agent_did: "did:key:zDeletedAgent", session_id: "deleted-session", caused_by_parent_request_id: "stage-done", caused_by_parent_request_doc_id: "{stage_doc_escaped}", content: "deleted task", execution_origin: "interactive", lifecycle_state: "pending", created_at: "2026-06-01T00:00:02Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.delete_agent",
        r#"mutation { delete_Agent(filter: { agent_did: { _eq: "did:key:zDeletedAgent" } }) { _docID } }"#,
    )
    .await
    .unwrap();
    assert_eq!(request_counts(&access, &scope).await.unwrap(), (3, 0));
    assert!(
        settle_trial(
            &[settling(&node, &access, &handle)],
            Duration::ZERO,
            Some(UNREACHED_DEADLINE)
        )
        .await
        .unwrap(),
        "an unclaimed pending request for a deleted/missing agent must not deadlock settle_trial"
    );

    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.locum_processing",
        &format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "processing" }}) {{ _docID }} }}"#,
            escape_graphql_string(&locum_req_doc)
        ),
    )
    .await
    .unwrap();
    assert_eq!(request_counts(&access, &scope).await.unwrap(), (3, 1));

    ConfigAccess::write_local(
        &home.node,
        "eval.test.settle.orphan.locum_completed",
        &format!(
            r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ lifecycle_state: "completed" }}) {{ _docID }} }}"#,
            escape_graphql_string(&locum_req_doc)
        ),
    )
    .await
    .unwrap();
    let engineer_access = managed_agent_access(&home, &access, &trial_agent).await;
    let clerk_binding =
        gents_store::identity::provision_agent_identity(home.node_identity.as_ref()).unwrap();
    let node_doc = access
        .transact_readonly("eval.test.settle.orphan.node_doc", |txn| {
            let node_did = home.did().to_owned();
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Node,
                    &node_did,
                    &node_did,
                )
                .await
                .map(|row| row.unwrap().0)
            })
        })
        .await
        .unwrap();
    engineer_access
        .transact_write("eval.test.settle.orphan.agent_signed_clerk", |txn| {
            let node_did = home.did().to_owned();
            let clerk_did = clerk_binding.agent_did.clone();
            let nonce = clerk_binding.creation_nonce.clone();
            let node_doc = node_doc.clone();
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "agent_did": clerk_did,
                                "creation_nonce": nonce,
                                "inference_profile_id": "frozen-profile",
                                "enabled": true,
                            }
                        }),
                    )
                    .await?;
                let doc = created_doc_id(&response, "Agent")?;
                txn.add_resource_relationship("Agent", &doc, "parent", "nodes", &node_doc)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();
    let clerk_did_escaped = escape_graphql_string(&clerk_binding.agent_did);
    write_filed(
        &engineer_access,
        "eval.test.settle.orphan.clerk_pending",
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "clerk-pending", purpose: "normal", node_did: "{node_did}", requester_did: "{trial_agent_escaped}", agent_did: "{clerk_did_escaped}", session_id: "clerk-session", caused_by_parent_request_id: "stage-done", caused_by_parent_request_doc_id: "{stage_doc_escaped}", content: "active", execution_origin: "interactive", lifecycle_state: "pending", created_at: "2026-06-01T00:00:03Z" }}) {{ _docID }} }}"#
        ),
    )
    .await;
    assert_eq!(
        request_counts(&access, &scope).await.unwrap(),
        (4, 1),
        "an Agent-signed enabled Agent's pending request must remain visible to the trial User and block quiescence"
    );
    close(home).await;
}

#[nuclei::test]
async fn foreign_calls_and_tools_are_excluded_while_delegated_and_triggered_trial_work_is_charged()
{
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, trial_agent) = configured_trial(dir.path(), "usage-isolation").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let node_did = escape_graphql_string(home.did());
    let trial_agent_escaped = escape_graphql_string(&trial_agent);
    let trial = managed_agent_access(&home, &access, &trial_agent).await;
    let node = ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    let writer = |request: &str| match request {
        "req-stage" | "req-audit" => &trial,
        _ => &node,
    };

    // Seed a trial task + trigger targeting the trial agent so triggered runs belong to this trial.
    ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.task",
        &format!(
            r#"mutation {{ create_Task(input: {{ task_id: "trial-task", node_did: "{node_did}", agent_did: "{trial_agent_escaped}", prompt_template: "work", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();
    ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.trigger",
        &format!(
            r#"mutation {{ create_Trigger(input: {{ trigger_id: "trial-trigger", node_did: "{node_did}", task_id: "trial-task", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();

    // 1. Trial stage request
    let stage_req = write_filed(&trial, "eval.test.usage.stage", &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "req-stage", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "{trial_agent_escaped}", session_id: "session-trial", content: "stage", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:00Z" }}) {{ _docID }} }}"#
        )).await;
    let stage_doc = created_doc_id(&stage_req, "AgentRequest").unwrap();

    // 2. Trial delegated child request
    let delegated_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.delegated", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "req-delegated", purpose: "normal", node_did: "{node_did}", requester_did: "{trial_agent_escaped}", agent_did: "did:key:zClerk", session_id: "session-clerk", caused_by_parent_request_id: "req-stage", caused_by_parent_request_doc_id: "{}", content: "clerk", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:01Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&stage_doc)
        )).await,
    )
    .await
    .unwrap();
    let delegated_doc = created_doc_id(&delegated_req, "AgentRequest").unwrap();

    // 3. Trial triggered request (runs in its own session, caused by trial-trigger)
    let triggered_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.triggered", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "req-triggered", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "did:key:zTriggeredWorker", session_id: "session-trig", caused_by_trigger_id: "trial-trigger", content: "triggered", execution_origin: "event", lifecycle_state: "completed", created_at: "2026-06-01T00:00:02Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let triggered_doc = created_doc_id(&triggered_req, "AgentRequest").unwrap();

    // 4. Trial title-audit request (must be excluded from charged usage)
    let audit_req = write_filed(&trial, "eval.test.usage.audit", &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "req-audit", purpose: "title-audit", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "{trial_agent_escaped}", session_id: "session-trial", content: "title", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:03Z" }}) {{ _docID }} }}"#
        )).await;
    let audit_doc = created_doc_id(&audit_req, "AgentRequest").unwrap();

    // 5. Foreign request on the same home (unrelated agent & session)
    let foreign_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.foreign", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "req-foreign", purpose: "normal", node_did: "{node_did}", requester_did: "did:key:zForeignUser", agent_did: "did:key:zForeignAgent", session_id: "session-foreign", content: "foreign", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-06-01T00:00:04Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let foreign_doc = created_doc_id(&foreign_req, "AgentRequest").unwrap();

    for (call_id, req_id, req_doc, input, output) in [
        ("call-stage", "req-stage", stage_doc.as_str(), 100, 20),
        (
            "call-delegated",
            "req-delegated",
            delegated_doc.as_str(),
            200,
            40,
        ),
        (
            "call-triggered",
            "req-triggered",
            triggered_doc.as_str(),
            300,
            60,
        ),
        ("call-audit", "req-audit", audit_doc.as_str(), 50, 5),
        (
            "call-foreign",
            "req-foreign",
            foreign_doc.as_str(),
            9999,
            8888,
        ),
    ] {
        write_filed(writer(req_id), "eval.test.usage.call", &format!(
                r#"mutation {{ create_InferenceCall(input: {{ call_id: "{call_id}", request_id: "{req_id}", request_doc_id: "{}", node_did: "{node_did}", call_kind: "inference", call_seq: 0, call_state: "completed", prompt_tokens: {input}, completion_tokens: {output} }}) {{ _docID }} }}"#,
                escape_graphql_string(req_doc)
            )).await;
    }

    for (key, req_id, req_doc, session_id, tool_name, started_at) in [
        (
            "tool-stage",
            "req-stage",
            stage_doc.as_str(),
            "session-trial",
            "config",
            "2026-06-01T00:00:01Z",
        ),
        (
            "tool-delegated",
            "req-delegated",
            delegated_doc.as_str(),
            "session-clerk",
            "db_query",
            "2026-06-01T00:00:02Z",
        ),
        (
            "tool-foreign",
            "req-foreign",
            foreign_doc.as_str(),
            "session-foreign",
            "foreign_tool",
            "2026-06-01T00:00:09Z",
        ),
    ] {
        write_filed(writer(req_id), "eval.test.usage.tool", &format!(
                r#"mutation {{ create_AgentToolCall(input: {{ tool_call_key: "{key}", request_id: "{req_id}", request_doc_id: "{}", session_id: "{session_id}", node_did: "{node_did}", tool_name: "{tool_name}", tool_call_id: "{key}", lifecycle_state: "completed", started_at: "{started_at}" }}) {{ _docID }} }}"#,
                escape_graphql_string(req_doc)
            )).await;
    }

    // A malformed foreign tool call with null tool_name must not break trial accounting.
    ConfigAccess::write_local(
        &home.node,
        "eval.test.usage.foreign_null_tool", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentToolCall(input: {{ tool_call_key: "tool-foreign-null", request_id: "req-foreign", request_doc_id: "{}", session_id: "session-foreign", node_did: "{node_did}", tool_name: null, tool_call_id: "tool-foreign-null", lifecycle_state: "completed", started_at: "2026-06-01T00:00:10Z" }}) {{ _docID }} }}"#,
            escape_graphql_string(&foreign_doc)
        )).await,
    )
    .await
    .unwrap();

    let mut scope = TrialScope::new(home.did(), "session-trial");
    scope.agent_dids.insert(trial_agent.clone());
    scope.stage_request_ids.insert("req-stage".into());
    let handle = TrialScopeHandle::new(scope.clone());

    let rows = trial_rows(&access, &scope).await.unwrap();
    let charged = trial_charge(&rows);
    assert_eq!(charged.calls, 3);
    assert_eq!(charged.usage.input_tokens, Some(600));
    assert_eq!(charged.usage.output_tokens, Some(120));
    assert_eq!(rows.tools.len(), 2);
    assert!(rows
        .tools
        .iter()
        .all(|tool| tool.tool_name != "foreign_tool"));

    let subject = subject_usage(&rows, "session-trial", &["req-stage"]).unwrap();
    assert_eq!(subject.requests, 1);
    assert_eq!(subject.turns.input_tokens, Some(100));
    assert_eq!(subject.turns.output_tokens, Some(20));
    assert_eq!(subject.tool_calls.direct.calls, 1);

    let live = LiveObserver::new(&access, home.did(), &handle, &[])
        .await
        .snapshot()
        .await
        .unwrap();
    assert_eq!(live.requests, 3);
    assert_eq!(live.model_turns, 3);
    assert_eq!(live.input_tokens, Some(600));
    assert_eq!(live.output_tokens, Some(120));
    assert_eq!(live.tool_calls, 2);
    assert!(!live.tools.contains_key("foreign_tool"));
    assert_eq!(
        live.last_tool.as_ref().map(|tool| tool.tool_name.as_str()),
        Some("db_query"),
        "foreign tool with a newer started_at must never shadow this trial's last_tool"
    );
    let contexts = live.session_contexts.unwrap();
    assert!(
        contexts
            .iter()
            .all(|context| context.session_id != "session-foreign"),
        "{contexts:?}"
    );
    close(home).await;
}

#[nuclei::test]
async fn foreign_failed_trigger_does_not_appear_in_failed_fires() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, trial_agent) = configured_trial(dir.path(), "trigger-isolation").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let agent_access = managed_agent_access(&home, &access, &trial_agent).await;
    let node_did = escape_graphql_string(home.did());
    let trial_agent_escaped = escape_graphql_string(&trial_agent);
    let since = "2026-06-01T00:00:00Z";

    // 1. Trigger targeting a task of the trial agent (not listed in scope.trigger_ids).
    ConfigAccess::write_local(
        &home.node,
        "eval.test.fire.trial_task",
        &format!(
            r#"mutation {{ create_Task(input: {{ task_id: "trial-task", node_did: "{node_did}", agent_did: "{trial_agent_escaped}", prompt_template: "go", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();
    ConfigAccess::write_local(
        &home.node,
        "eval.test.fire.trial_trigger",
        &format!(
            r#"mutation {{ create_Trigger(input: {{ trigger_id: "trial-broken", node_did: "{node_did}", task_id: "trial-task", enabled: true, last_status: "error", last_error: "trial boom", last_attempt_at: "{since}" }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();

    // 2. Trigger signed by the trial Engineer with a missing task (provenance-scoped).
    agent_access
        .write(
            "eval.test.fire.engineer_trigger",
            &format!(
                r#"mutation {{ create_Trigger(input: {{ trigger_id: "engineer-broken", node_did: "{node_did}", task_id: "missing-task", enabled: true, last_status: "error", last_error: "missing task", last_attempt_at: "{since}" }}) {{ _docID }} }}"#
            ),
        )
        .await
        .unwrap();

    // 3. Foreign task + failed foreign trigger on the same home.
    ConfigAccess::write_local(
        &home.node,
        "eval.test.fire.foreign_task",
        &format!(
            r#"mutation {{ create_Task(input: {{ task_id: "foreign-task", node_did: "{node_did}", agent_did: "did:key:zForeignAgent", prompt_template: "go", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();
    ConfigAccess::write_local(
        &home.node,
        "eval.test.fire.foreign_trigger",
        &format!(
            r#"mutation {{ create_Trigger(input: {{ trigger_id: "foreign-broken", node_did: "{node_did}", task_id: "foreign-task", enabled: true, last_status: "error", last_error: "foreign boom", last_attempt_at: "{since}", last_fired_source_doc_id: "seed-1" }}) {{ _docID }} }}"#
        ),
    )
    .await
    .unwrap();

    let mut scope = TrialScope::new(home.did(), "trial-session");
    scope.agent_dids.insert(trial_agent);

    let all = failed_fires(&access, &scope, since, None).await.unwrap();
    assert_eq!(all.failures, [FireFailure::Error, FireFailure::Error]);
    let detail = all.detail.as_deref().unwrap_or_default();
    assert!(detail.contains("trial-broken"), "{detail}");
    assert!(detail.contains("engineer-broken"), "{detail}");
    assert!(!detail.contains("foreign-broken"), "{detail}");

    let seed = failed_fires(&access, &scope, since, Some("seed-1"))
        .await
        .unwrap();
    assert!(
        seed.failures.is_empty(),
        "a foreign trigger failing on the same source doc must not appear: {seed:?}"
    );

    let single_foreign = failed_fires_of_trigger(&access, &scope, since, "foreign-broken")
        .await
        .unwrap();
    assert!(
        single_foreign.failures.is_empty(),
        "failed_fires_of_trigger must exclude foreign triggers: {single_foreign:?}"
    );
    close(home).await;
}

#[nuclei::test]
async fn root_grants_scopes_workspace_root_reader_strictly_to_trial_agents() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, trial_agent) = configured_trial(dir.path(), "root-grant-isolation").await;
    let access = home.client_access(&spec.evaluator_did).unwrap();
    let engineer_access = managed_agent_access(&home, &access, &trial_agent).await;
    let workspace = dir.path().join("workspace");
    let root = workspace.to_str().unwrap();

    // Provision a trial clerk created (signed) by the trial's Engineer, and an unrelated foreign agent.
    let clerk_binding =
        gents_store::identity::provision_agent_identity(home.node_identity.as_ref()).unwrap();
    let foreign_binding =
        gents_store::identity::provision_agent_identity(home.node_identity.as_ref()).unwrap();
    let node_doc = access
        .transact_readonly("eval.test.root_grants.node_doc", |txn| {
            let node_did = home.did().to_owned();
            Box::pin(async move {
                gents_documents::read_desired_state_record_in_txn(
                    txn,
                    gents_store::collection::Collection::Node,
                    &node_did,
                    &node_did,
                )
                .await
                .map(|row| row.unwrap().0)
            })
        })
        .await
        .unwrap();

    // Trial clerk signed by trial Engineer:
    engineer_access
        .transact_write("eval.test.root_grants.create_clerk", |txn| {
            let node_did = home.did().to_owned();
            let clerk_did = clerk_binding.agent_did.clone();
            let nonce = clerk_binding.creation_nonce.clone();
            let node_doc = node_doc.clone();
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(
                        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "agent_did": clerk_did,
                                "creation_nonce": nonce,
                                "inference_profile_id": "frozen-profile",
                                "enabled": true,
                            }
                        }),
                    )
                    .await?;
                let doc = created_doc_id(&response, "Agent")?;
                txn.add_resource_relationship("Agent", &doc, "parent", "nodes", &node_doc)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    // Foreign agent created by an unrelated User identity (not the trial's Engineer):
    let foreign_user = gents_store::identity::KeyIdentity::load_or_create(
        dir.path().join("foreign-user.key"),
        None,
    )
    .unwrap();
    let foreign_did_identity = ::identity::Did::new(foreign_user.did()).unwrap();
    let node_owner =
        ConfigAccess::local_runtime(home.node.clone(), home.node_identity.clone()).unwrap();
    gents_store::identity::GrantSet::for_recipient(gents_store::identity::Recipient::InitUser)
        .grant_direct(&node_owner, &foreign_did_identity)
        .await
        .unwrap();
    let foreign_endpoint = gents_store::config_client::GraphqlEndpoint::as_principal(
        home.graphql_endpoint(),
        foreign_user.did(),
    )
    .with_client_signing_capability(foreign_user.client_signing_capability().unwrap())
    .unwrap()
    .with_client_signed_agent_creates();
    let foreign_access = ConfigAccess::Graphql(foreign_endpoint);
    foreign_access
        .transact_write("eval.test.root_grants.create_foreign", |txn| {
            let node_did = home.did().to_owned();
            let foreign_agent = foreign_binding.agent_did.clone();
            let nonce = foreign_binding.creation_nonce.clone();
            let node_doc = node_doc.clone();
            Box::pin(async move {
                let response = txn
                    .execute_client_signed_create(
                        "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "agent_did": foreign_agent,
                                "creation_nonce": nonce,
                                "inference_profile_id": "frozen-profile",
                                "enabled": true,
                            }
                        }),
                        gents_protocol::schemas::AGENT,
                    )
                    .await?;
                let doc = created_doc_id(&response, "Agent")?;
                txn.add_resource_relationship("Agent", &doc, "parent", "nodes", &node_doc)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    // Publish a canonical NodeReadiness snapshot marking BOTH clerk and foreign_agent as WorkspaceRootReaderMissing.
    let mut readiness_agents = vec![
        AgentReadinessEntry {
            agent_did: trial_agent.clone(),
            state: AgentReadinessState::Ready,
            reason: None,
            effective_inference: None,
        },
        AgentReadinessEntry {
            agent_did: clerk_binding.agent_did.clone(),
            state: AgentReadinessState::Unavailable,
            reason: Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
            effective_inference: None,
        },
        AgentReadinessEntry {
            agent_did: foreign_binding.agent_did.clone(),
            state: AgentReadinessState::Unavailable,
            reason: Some(AgentReadinessUnavailableReason::WorkspaceRootReaderMissing),
            effective_inference: None,
        },
    ];
    readiness_agents.sort_by(|left, right| left.agent_did.cmp(&right.agent_did));
    let snapshot = NodeReadinessSnapshot {
        format_version: NODE_READINESS_FORMAT_VERSION,
        process_state: NodeReadinessProcessState::Ready,
        active_generation: 2,
        router_generation: 2,
        default_agent_did: trial_agent.clone(),
        agents: readiness_agents,
        router_failed: false,
    };
    let snapshot_json = serde_json::to_string(&snapshot).unwrap();
    node_owner
        .transact_write("eval.test.root_grants.readiness", |txn| {
            let node_did = home.did().to_owned();
            let node_doc = node_doc.clone();
            let snapshot_json = snapshot_json.clone();
            Box::pin(async move {
                let response = txn
                    .execute_with_variables(
                        "mutation($input: NodeReadinessMutationInputArg!) { create_NodeReadiness(input: $input) { _docID } }",
                        &json!({
                            "input": {
                                "node_did": node_did,
                                "node_doc_id": node_doc,
                                "parent_linked": true,
                                "snapshot_json": snapshot_json,
                                "updated_at": "2026-06-01T00:00:00Z",
                            }
                        }),
                    )
                    .await?;
                let doc = created_doc_id(&response, "NodeReadiness")?;
                txn.add_resource_relationship("NodeReadiness", &doc, "parent", "nodes", &node_doc)
                    .await?;
                Ok::<_, anyhow::Error>(())
            })
        })
        .await
        .unwrap();

    let mut scope = TrialScope::new(home.did(), "trial-session");
    scope.agent_dids.insert(trial_agent.clone());
    let handle = TrialScopeHandle::new(scope);
    let mut granted = BTreeSet::new();

    grant_pending_root_readers_within(&access, &handle, &workspace, &mut granted, Duration::ZERO)
        .await
        .unwrap();

    assert!(
        granted.contains(&clerk_binding.agent_did),
        "an agent created by this trial's Engineer must be granted the trial root"
    );
    assert!(
        !granted.contains(&foreign_binding.agent_did),
        "a foreign unavailable agent must never be granted this trial's WorkspaceRoot"
    );

    let published =
        gents_session::surface_root::root_publication::show_workspace_root_with_readers(
            &access, root,
        )
        .await
        .expect("trial workspace root is published");
    let gents_protocol::operations::workspace_root::WorkspaceRootReaders::Known { agents } =
        published.readers
    else {
        panic!(
            "trial User must observe WorkspaceRoot readers: {:?}",
            published.readers
        );
    };
    assert!(
        agents.contains(&clerk_binding.agent_did),
        "clerk must hold ACP reader on the trial WorkspaceRoot: {agents:?}"
    );
    assert!(
        !agents.contains(&foreign_binding.agent_did),
        "foreign agent must NOT hold ACP reader on the trial WorkspaceRoot: {agents:?}"
    );
    close(home).await;
}

#[test]
fn lineage_closure_respects_physical_parent_precedence_remote_children_retries_and_session_chains()
{
    let mut scope = TrialScope::new("did:key:node-a", "session-root");
    scope.stage_request_ids.insert("req-stage".into());
    scope.seed_doc_ids.insert("seed-doc-1".into());

    let sessions = vec![
        SessionRefRow {
            session_id: Some("session-child".into()),
            started_by_session_id: Some("session-root".into()),
        },
        SessionRefRow {
            session_id: Some("session-grandchild".into()),
            started_by_session_id: Some("session-child".into()),
        },
        SessionRefRow {
            session_id: Some("session-foreign".into()),
            started_by_session_id: None,
        },
    ];

    let req = |doc_id: &str, request_id: &str, node_did: &str, session_id: &str| RequestRow {
        doc_id: doc_id.into(),
        request_id: Some(request_id.into()),
        purpose: Some("normal".into()),
        node_did: Some(node_did.into()),
        session_id: Some(session_id.into()),
        ..Default::default()
    };

    let stage = req("doc-stage", "req-stage", "did:key:node-a", "session-root");
    let mut remote_child = req("doc-remote", "req-remote", "did:key:node-b", "session-b");
    remote_child.caused_by_parent_request_doc_id = Some("doc-stage".into());
    remote_child.caused_by_parent_request_id = Some("req-stage".into());

    let mut grandchild = req(
        "doc-grandchild",
        "req-grandchild",
        "did:key:node-a",
        "session-grandchild",
    );
    grandchild.caused_by_parent_request_doc_id = Some("doc-remote".into());

    let mut retry = req("doc-retry", "req-retry", "did:key:node-a", "session-root");
    retry.retry_parent_request_doc_id = Some("doc-stage".into());

    let mut seeded = req("doc-seeded", "req-seeded", "did:key:node-a", "session-trig");
    seeded.caused_by_source_doc_id = Some("seed-doc-1".into());

    // Contradictory physical parent MUST NOT be overridden by matching logical parent ID.
    let mut spoofed = req(
        "doc-spoofed",
        "req-spoofed",
        "did:key:node-a",
        "session-foreign",
    );
    spoofed.caused_by_parent_request_doc_id = Some("doc-foreign-parent".into());
    spoofed.caused_by_parent_request_id = Some("req-stage".into());

    // Cross-node request sharing the same session_id without a physical parent edge is excluded.
    let remote_same_session = req(
        "doc-remote-collision",
        "req-collision",
        "did:key:node-b",
        "session-root",
    );

    // Legitimate child message into an existing session must not absorb unrelated prior requests in that session.
    let mut cross_session_msg = req(
        "doc-cross-msg",
        "req-cross-msg",
        "did:key:node-a",
        "session-foreign",
    );
    cross_session_msg.caused_by_parent_request_doc_id = Some("doc-stage".into());
    let foreign_prior = req(
        "doc-foreign-prior",
        "req-foreign-prior",
        "did:key:node-a",
        "session-foreign",
    );

    let result = close_request_lineage(
        &scope,
        BTreeSet::new(),
        BTreeSet::new(),
        &sessions,
        vec![
            stage,
            remote_child,
            grandchild,
            retry,
            seeded,
            spoofed,
            remote_same_session,
            cross_session_msg,
            foreign_prior,
        ],
    );
    let kept: BTreeSet<&str> = result
        .requests
        .iter()
        .map(|row| row.doc_id.as_str())
        .collect();
    assert_eq!(
        kept,
        BTreeSet::from([
            "doc-stage",
            "doc-remote",
            "doc-grandchild",
            "doc-retry",
            "doc-seeded",
            "doc-cross-msg",
        ])
    );
    assert_eq!(
        result
            .request_doc_nodes
            .get("doc-remote")
            .and_then(Option::as_deref),
        Some("did:key:node-b")
    );
}

#[test]
fn trial_scope_record_round_trips_all_roots() {
    let mut scope = TrialScope::new("did:key:node-a", "session-root");
    scope.agent_dids.insert("did:key:agent-1".into());
    scope.agent_dids.insert("did:key:agent-2".into());
    scope.trigger_ids.insert("trig-1".into());
    scope.session_ids.insert("session-fixture".into());
    scope.stage_request_ids.insert("req-1".into());
    scope.seed_doc_ids.insert("seed-1".into());

    let record = scope.to_record();
    let restored = TrialScope::from_record("did:key:node-a", "session-root", Some(&record));
    assert_eq!(restored.agent_dids, scope.agent_dids);
    assert_eq!(restored.trigger_ids, scope.trigger_ids);
    assert_eq!(restored.session_ids, scope.session_ids);
    assert_eq!(restored.stage_request_ids, scope.stage_request_ids);
    assert_eq!(restored.seed_doc_ids, scope.seed_doc_ids);
}
