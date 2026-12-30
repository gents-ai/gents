use std::sync::Arc;

use serde_json::{json, Value};

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{actor_context, exec_as, grant_agent_nac, open_encrypted_node, TestResult};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;

async fn create_vars(
    node: &defra_node::Node,
    actor: &identity::Did,
    col: &str,
    input: Value,
) -> TestResult<String> {
    let q = format!(
        "mutation($input: {col}MutationInputArg!) {{ create_{col}(input: $input) {{ _docID }} }}"
    );
    let request = defra_node::QueryRequest::new(&q)
        .with_identity(Some(actor.clone()))
        .with_context(actor_context(actor.as_str()))
        .with_variables(json!({ "input": input }));
    let response = node.execute_request(request).await;
    if response.has_errors() {
        return Err(format!("GraphQL errors for {actor}: {:?}", response.errors).into());
    }
    Ok(crate::graphql::created_doc_id(
        &json!({ "data": response.data }),
        col,
    )?)
}

async fn link_parent(
    acp: &Arc<dyn acp::DocumentACP>,
    actor: &identity::Did,
    household_id: &str,
    parent_res: &str,
    parent_id: &str,
    child_res: &str,
    child_id: &str,
) -> TestResult {
    acp.add_relationship(
        actor,
        acp::Subject::entity_set(parent_res, parent_id, ""),
        household_id,
        child_res,
        child_id,
        "parent",
        &[],
    )
    .await?;
    Ok(())
}

#[nuclei::test]
async fn logical_uuids_import_coords_fork_segments_and_deleted_workspace_provenance_migrate_cleanly(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(97, 4).await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();
    let ag = agent_did.as_str();
    let req_uuid = "c651deed-fec4-4439-81e2-1cb498013320";
    let deleted_ws_id = "bae-00000000-0000-4000-8000-000000000001";
    let import_coord = "import:ext:claude:sess-import";

    let src = open_legacy_node(&fixture).await?;
    grant_agent_nac(&src, &fixture.owner, ag).await?;
    let acp = src.document_acp();

    let old_node = create_vars(
        &src,
        &fixture.owner,
        "Node",
        json!({ "node_did": nd, "display_name": "FK Audit Home", "enabled": true }),
    )
    .await?;
    for rel in ["runtime_reader", "attestor"] {
        acp.add_actor_relationship(
            &fixture.owner,
            &node_did,
            &household_id,
            "nodes",
            &old_node,
            rel,
            &[],
        )
        .await?;
    }

    let old_agent = create_vars(
        &src,
        &fixture.owner,
        "Agent",
        json!({
            "node_did": nd,
            "agent_did": ag,
            "creation_nonce": agent_binding.creation_nonce,
            "display_name": "fk-agent",
            "enabled": true,
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "nodes",
        &old_node,
        "agents",
        &old_agent,
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;
    let old_session = create_vars(
        &src,
        &fixture.owner,
        "AgentSession",
        json!({
            "node_did": nd,
            "agent_did": ag,
            "requester_did": ow,
            "session_id": "sess-origin",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "agents",
        &old_agent,
        "sessions",
        &old_session,
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "working_agent",
        &[],
    )
    .await?;

    let old_ws = create_vars(
        &src,
        &fixture.owner,
        "SourceWorkspace",
        json!({
            "workspace_id": "ws-live",
            "node_did": nd,
            "tenant_id": "default",
            "kind": "pack",
            "display_name": "Live WS",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await?;

    let _live_receipt = create_vars(
        &src,
        &node_did,
        "SourceReceipt",
        json!({
            "_nodeID": old_node,
            "_workspaceID": old_ws,
            "receipt_id": "rcpt-live",
            "attempt_id": "build:1",
            "sequence": 1,
            "phase": "build",
            "kind": "pack",
            "source_digest": "sha256:aaa",
            "outcome": "built",
            "requester_did": ag,
            "caused_by_request_doc_id": req_uuid,
            "created_at": "2026-01-01T00:01:00Z",
        }),
    )
    .await?;
    let _retired_receipt = create_vars(
        &src,
        &node_did,
        "SourceReceipt",
        json!({
            "_nodeID": old_node,
            "_workspaceID": deleted_ws_id,
            "receipt_id": "rcpt-retired",
            "attempt_id": "retire:1",
            "sequence": 2,
            "phase": "retire",
            "kind": "pack",
            "source_digest": "sha256:bbb",
            "outcome": "source_deleted",
            "requester_did": ag,
            "caused_by_request_doc_id": req_uuid,
            "created_at": "2026-01-01T00:02:00Z",
        }),
    )
    .await?;

    let old_memory = create_vars(
        &src,
        &agent_did,
        "AgentMemory",
        json!({
            "memory_key": format!("{ag}:hash-1"),
            "node_did": nd,
            "agent_did": ag,
            "session_id": "sess-origin",
            "session_doc_id": old_session,
            "request_doc_id": req_uuid,
            "creator_did": ag,
            "source": "agent",
            "kind": "fact",
            "text": "remembered fact",
            "content_hash": "hash-1",
            "created_at": "2026-01-01T00:03:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "agents",
        &old_agent,
        "agent_memory_facts",
        &old_memory,
    )
    .await?;

    let old_req = create_vars(
        &src,
        &fixture.owner,
        "AgentRequest",
        json!({
            "session_doc_id": old_session,
            "agent_doc_id": old_agent,
            "request_id": req_uuid,
            "node_did": nd,
            "agent_did": ag,
            "requester_did": ow,
            "session_id": "sess-origin",
            "purpose": "normal",
            "content": "hello",
            "lifecycle_state": "completed",
            "created_at": "2026-01-01T00:04:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "agents",
        &old_agent,
        "delivered_requests",
        &old_req,
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("sessions", &old_session, ""),
        &household_id,
        "delivered_requests",
        &old_req,
        "session",
        &[],
    )
    .await?;

    let old_origin_seg = create_vars(
        &src,
        &agent_did,
        "AgentOutputSegment",
        json!({
            "node_did": nd,
            "session_id": "sess-origin",
            "request_doc_id": old_req,
            "source": { "kind": "authored", "key": "k0" },
            "source_key": "authored:k0",
            "ordinal": 0,
            "payload": "hello",
            "created_at": "2026-01-01T00:04:01Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "children",
        &old_origin_seg,
    )
    .await?;

    let old_origin_msg = create_vars(
        &src,
        &agent_did,
        "AgentMessage",
        json!({
            "session_doc_id": old_session,
            "node_did": nd,
            "session_id": "sess-origin",
            "request_doc_id": old_req,
            "message_key": format!("authored:{old_req}:k0"),
            "sequence": 1,
            "role": "assistant",
            "publication": { "kind": "request_execution", "execution_generation": "gen-1" },
            "outcome": "complete",
            "blocks": [{ "kind": "text", "text": { "output": { "close_doc_id": old_origin_seg, "stream": 0 }, "presentation": "full" } }],
            "created_at": "2026-01-01T00:04:02Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "children",
        &old_origin_msg,
    )
    .await?;

    let old_fork_session = create_vars(
        &src,
        &fixture.owner,
        "AgentSession",
        json!({
            "node_did": nd,
            "agent_did": ag,
            "requester_did": ow,
            "session_id": "sess-fork",
            "created_at": "2026-01-01T00:00:01Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "agents",
        &old_agent,
        "sessions",
        &old_fork_session,
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "sessions",
        &old_fork_session,
        "working_agent",
        &[],
    )
    .await?;

    let old_fork_seg = create_vars(
        &src,
        &agent_did,
        "AgentOutputSegment",
        json!({
            "node_did": nd,
            "session_id": "sess-fork",
            "request_doc_id": old_origin_seg,
            "source": { "kind": "authored", "key": "k0" },
            "source_key": "authored:k0",
            "ordinal": 0,
            "payload": "hello",
            "created_at": "2026-01-01T00:05:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_fork_session,
        "children",
        &old_fork_seg,
    )
    .await?;

    let old_fork_msg = create_vars(
        &src,
        &agent_did,
        "AgentMessage",
        json!({
            "session_doc_id": old_fork_session,
            "node_did": nd,
            "session_id": "sess-fork",
            "message_key": "fork:1",
            "sequence": 1,
            "role": "assistant",
            "publication": { "kind": "fork", "origin_message_doc_id": old_origin_msg },
            "outcome": "complete",
            "blocks": [{ "kind": "text", "text": { "output": { "close_doc_id": old_origin_seg, "stream": 0 }, "presentation": "full" } }],
            "created_at": "2026-01-01T00:05:01Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_fork_session,
        "children",
        &old_fork_msg,
    )
    .await?;

    let old_import_seg = create_vars(
        &src,
        &agent_did,
        "AgentOutputSegment",
        json!({
            "node_did": nd,
            "session_id": "ext:claude:sess-import",
            "request_doc_id": import_coord,
            "source": { "kind": "authored", "key": "ext:claude:n1:0" },
            "source_key": "authored:ext:claude:n1:0",
            "ordinal": 0,
            "payload": "imported",
            "created_at": "2026-01-01T00:06:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "children",
        &old_import_seg,
    )
    .await?;

    let old_import_call = create_vars(
        &src,
        &agent_did,
        "InferenceCall",
        json!({
            "call_id": "ext:claude:sess-import:c1",
            "request_id": import_coord,
            "request_doc_id": import_coord,
            "session_id": "ext:claude:sess-import",
            "node_did": nd,
            "agent_did": ag,
            "backend_id": "external:claude",
            "call_kind": "inference",
            "call_seq": 0,
            "attempt": 1,
            "call_state": "completed",
            "queued_at": "2026-01-01T00:06:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "children",
        &old_import_call,
    )
    .await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let report =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await?
            .expect("migration should produce report");
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);
    drop(lock);

    let dst = open_encrypted_node(&fixture.data, &fixture.key, nd).await?;
    let ws_resp = exec_as(&dst, &fixture.owner, "{ SourceWorkspace { _docID } }").await?;
    let new_ws = ws_resp["data"]["SourceWorkspace"][0]["_docID"]
        .as_str()
        .expect("migrated SourceWorkspace");
    assert_ne!(new_ws, old_ws);

    let rcpt_resp = exec_as(
        &dst,
        &fixture.owner,
        "{ SourceReceipt(order: { sequence: ASC }) { receipt_id _workspaceID caused_by_request_doc_id } }",
    )
    .await?;
    let rcpts = rcpt_resp["data"]["SourceReceipt"].as_array().unwrap();
    assert_eq!(rcpts.len(), 2);
    assert_eq!(rcpts[0]["receipt_id"], "rcpt-live");
    assert_eq!(rcpts[0]["_workspaceID"], new_ws);
    assert_eq!(rcpts[0]["caused_by_request_doc_id"], req_uuid);
    assert_eq!(rcpts[1]["receipt_id"], "rcpt-retired");
    assert_eq!(rcpts[1]["_workspaceID"], deleted_ws_id);
    assert_eq!(rcpts[1]["caused_by_request_doc_id"], req_uuid);

    let sess_resp = exec_as(
        &dst,
        &fixture.owner,
        r#"{ AgentSession(filter: { session_id: { _eq: "sess-origin" } }) { _docID } }"#,
    )
    .await?;
    let new_session = sess_resp["data"]["AgentSession"][0]["_docID"]
        .as_str()
        .expect("migrated AgentSession");
    let mem_resp = exec_as(
        &dst,
        &fixture.owner,
        "{ AgentMemory { session_doc_id request_doc_id } }",
    )
    .await?;
    assert_eq!(
        mem_resp["data"]["AgentMemory"][0]["session_doc_id"],
        new_session
    );
    assert_eq!(
        mem_resp["data"]["AgentMemory"][0]["request_doc_id"],
        req_uuid
    );

    let call_resp = exec_as(&dst, &fixture.owner, "{ InferenceCall { request_doc_id } }").await?;
    assert_eq!(
        call_resp["data"]["InferenceCall"][0]["request_doc_id"],
        import_coord
    );

    let seg_resp = exec_as(
        &dst,
        &fixture.owner,
        "{ AgentOutputSegment { _docID session_id request_doc_id } }",
    )
    .await?;
    let segs = seg_resp["data"]["AgentOutputSegment"].as_array().unwrap();
    let new_origin_seg = segs
        .iter()
        .find(|r| r["session_id"] == "sess-origin")
        .and_then(|r| r["_docID"].as_str())
        .expect("origin segment");
    let fork_seg_req = segs
        .iter()
        .find(|r| r["session_id"] == "sess-fork")
        .and_then(|r| r["request_doc_id"].as_str())
        .expect("fork segment");
    let import_seg_req = segs
        .iter()
        .find(|r| r["session_id"] == "ext:claude:sess-import")
        .and_then(|r| r["request_doc_id"].as_str())
        .expect("import segment");
    assert_ne!(new_origin_seg, old_origin_seg);
    assert_eq!(fork_seg_req, new_origin_seg);
    assert_eq!(import_seg_req, import_coord);

    let msg_resp = exec_as(
        &dst,
        &fixture.owner,
        "{ AgentMessage { _docID session_id publication } }",
    )
    .await?;
    let msgs = msg_resp["data"]["AgentMessage"].as_array().unwrap();
    let new_origin_msg = msgs
        .iter()
        .find(|r| r["session_id"] == "sess-origin")
        .and_then(|r| r["_docID"].as_str())
        .expect("origin message");
    let fork_pub_origin = msgs
        .iter()
        .find(|r| r["session_id"] == "sess-fork")
        .and_then(|r| r["publication"]["origin_message_doc_id"].as_str())
        .expect("fork publication origin_message_doc_id");
    assert_ne!(new_origin_msg, old_origin_msg);
    assert_eq!(fork_pub_origin, new_origin_msg);

    dst.shutdown().await?;
    drop(dst);
    home::wait_for_engine_release(&fixture.data).await?;
    Ok(())
}

#[nuclei::test]
async fn unresolved_non_import_request_doc_id_still_fails_closed() -> TestResult {
    let fixture = create_legacy_pre_governed_home(98, 4).await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();
    let ag = agent_did.as_str();

    let src = open_legacy_node(&fixture).await?;
    grant_agent_nac(&src, &fixture.owner, ag).await?;
    let acp = src.document_acp();

    let old_node = create_vars(
        &src,
        &fixture.owner,
        "Node",
        json!({ "node_did": nd, "display_name": "Strict FK Home", "enabled": true }),
    )
    .await?;
    for rel in ["runtime_reader", "attestor"] {
        acp.add_actor_relationship(
            &fixture.owner,
            &node_did,
            &household_id,
            "nodes",
            &old_node,
            rel,
            &[],
        )
        .await?;
    }
    let old_agent = create_vars(
        &src,
        &fixture.owner,
        "Agent",
        json!({
            "node_did": nd,
            "agent_did": ag,
            "creation_nonce": agent_binding.creation_nonce,
            "display_name": "strict-agent",
            "enabled": true,
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "nodes",
        &old_node,
        "agents",
        &old_agent,
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;
    let old_session = create_vars(
        &src,
        &fixture.owner,
        "AgentSession",
        json!({
            "node_did": nd,
            "agent_did": ag,
            "requester_did": ow,
            "session_id": "sess-strict",
            "created_at": "2026-01-01T00:00:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &fixture.owner,
        &household_id,
        "agents",
        &old_agent,
        "sessions",
        &old_session,
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "working_agent",
        &[],
    )
    .await?;
    let dangling_call = create_vars(
        &src,
        &agent_did,
        "InferenceCall",
        json!({
            "call_id": "call-dangling",
            "request_id": "req-1",
            "request_doc_id": "bae-missing-request-doc",
            "session_id": "sess-strict",
            "node_did": nd,
            "agent_did": ag,
            "backend_id": "openai",
            "call_kind": "inference",
            "call_seq": 0,
            "attempt": 1,
            "call_state": "completed",
            "queued_at": "2026-01-01T00:01:00Z",
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_did,
        &household_id,
        "sessions",
        &old_session,
        "children",
        &dangling_call,
    )
    .await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let err = execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
        .await
        .expect_err("dangling non-import InferenceCall.request_doc_id must fail closed");
    assert!(
        err.to_string().contains("InferenceCall.request_doc_id"),
        "expected unresolved InferenceCall.request_doc_id error, got: {err}"
    );
    drop(lock);
    Ok(())
}
