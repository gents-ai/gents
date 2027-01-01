use std::sync::Arc;

use gents_protocol::request_input::{
    QueueDelivery, QueuePolicy, QueuePosition, QueueSource, RequestInput, RequestQueue,
};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde_json::{json, Value};

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{
    actor_context, create_actor_did, create_as, exec_as, grant_agent_nac, open_encrypted_node,
    TestResult,
};
use crate::graphql::{commit_holds_field, escape_graphql_string, FIELD_COMMIT_SELECTION};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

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

async fn payload_commit_cid(
    node: &defra_node::Node,
    actor: &identity::Did,
    doc_id: &str,
) -> TestResult<String> {
    let query = format!(
        r#"query {{ _commits(docID: "{}") {{ {FIELD_COMMIT_SELECTION} }} }}"#,
        escape_graphql_string(doc_id)
    );
    let resp = exec_as(node, actor, &query).await?;
    resp.pointer("/data/_commits")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|v| commit_holds_field(v, "payload"))
                .and_then(|v| v.get("cid").and_then(Value::as_str))
        })
        .map(str::to_owned)
        .ok_or_else(|| format!("missing payload field commit CID for {doc_id}").into())
}

#[allow(clippy::too_many_arguments)]
async fn seed_agent_with_session(
    src: &defra_node::Node,
    acp: &Arc<dyn acp::DocumentACP>,
    owner: &identity::Did,
    household_id: &str,
    nd: &str,
    old_node: &str,
    id: &str,
    nonce: &str,
    agent_did: &identity::Did,
) -> TestResult<(String, String)> {
    let ag = agent_did.as_str();
    let old_agent = create_vars(
        src,
        owner,
        "Agent",
        json!({
            "agent_did": ag,
            "creation_nonce": nonce,
            "node_did": nd,
            "display_name": format!("Batch {id}"),
            "enabled": true
        }),
    )
    .await?;
    link_parent(
        acp,
        owner,
        household_id,
        "nodes",
        old_node,
        "agents",
        &old_agent,
    )
    .await?;
    acp.add_actor_relationship(
        owner,
        agent_did,
        household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;
    let old_sess = create_vars(
        src,
        owner,
        "AgentSession",
        json!({
            "session_id": format!("sess-{id}"),
            "node_did": nd,
            "requester_did": owner.as_str(),
            "agent_did": ag,
            "created_at": "2026-01-01T00:00:00Z"
        }),
    )
    .await?;
    link_parent(
        acp,
        owner,
        household_id,
        "agents",
        &old_agent,
        "sessions",
        &old_sess,
    )
    .await?;
    acp.add_actor_relationship(
        owner,
        agent_did,
        household_id,
        "sessions",
        &old_sess,
        "working_agent",
        &[],
    )
    .await?;
    Ok((old_agent, old_sess))
}

#[nuclei::test]
async fn batched_phase1_replay_preserves_counts_cids_acp_and_self_fks_across_batch_boundaries(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(95, 4).await?;
    let agent_a_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_b_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_a_did = identity::Did::new(&agent_a_binding.agent_did)?;
    let agent_b_did = identity::Did::new(&agent_b_binding.agent_did)?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();
    let ag_a = agent_a_did.as_str();
    let ag_b = agent_b_did.as_str();

    let src = open_legacy_node(&fixture).await?;
    grant_agent_nac(&src, &fixture.owner, ag_a).await?;
    grant_agent_nac(&src, &fixture.owner, ag_b).await?;

    let old_node = create_vars(
        &src,
        &fixture.owner,
        "Node",
        json!({ "node_did": nd, "display_name": "BatchHome", "enabled": true }),
    )
    .await?;
    let acp = src.document_acp();
    for rel in ["runtime_reader", "attestor", "tenant_creator"] {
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

    let (old_agent_a, old_sess_a) = seed_agent_with_session(
        &src,
        &acp,
        &fixture.owner,
        &household_id,
        nd,
        &old_node,
        "a",
        &agent_a_binding.creation_nonce,
        &agent_a_did,
    )
    .await?;
    let (_, old_sess_b) = seed_agent_with_session(
        &src,
        &acp,
        &fixture.owner,
        &household_id,
        nd,
        &old_node,
        "b",
        &agent_b_binding.creation_nonce,
        &agent_b_did,
    )
    .await?;

    let make_req = |rid: &str, ts: &str, input: RequestInput| {
        json!({
            "request_id": rid, "purpose": "normal", "node_did": nd, "requester_did": ow,
            "agent_did": ag_a, "session_id": "sess-a", "session_doc_id": old_sess_a,
            "agent_doc_id": old_agent_a, "retry_key": format!("rk-{rid}"), "content": rid,
            "lifecycle_state": "completed", "created_at": ts,
            "input": serde_json::to_value(input).unwrap()
        })
    };
    let queued_input = |slot: &str, replaces: &str| RequestInput {
        queue: Some(RequestQueue {
            source: QueueSource::User,
            policy: QueuePolicy::Coalesce,
            delivery: QueueDelivery::Queue,
            position: Some(QueuePosition {
                slot_request_doc_id: slot.to_owned(),
                replaces_request_doc_id: replaces.to_owned(),
            }),
            key: None,
            queued_after_request_id: None,
            interrupted_request_id: None,
            background_completion_wake_version: None,
        }),
        ..RequestInput::default()
    };
    let old_req_root = create_vars(
        &src,
        &fixture.owner,
        "AgentRequest",
        make_req("req-root", "2026-01-01T00:00:01Z", RequestInput::default()),
    )
    .await?;
    let old_req_child = create_vars(
        &src,
        &fixture.owner,
        "AgentRequest",
        make_req(
            "req-child",
            "2026-01-01T00:00:02Z",
            queued_input(&old_req_root, &old_req_root),
        ),
    )
    .await?;
    let old_req_grand = create_vars(
        &src,
        &fixture.owner,
        "AgentRequest",
        make_req(
            "req-grandchild",
            "2026-01-01T00:00:03Z",
            queued_input(&old_req_root, &old_req_child),
        ),
    )
    .await?;
    let req_ids = [&old_req_root, &old_req_child, &old_req_grand];
    for req_id in req_ids {
        link_parent(
            &acp,
            &fixture.owner,
            &household_id,
            "agents",
            &old_agent_a,
            "delivered_requests",
            req_id,
        )
        .await?;
    }

    let upd_req = "mutation($docID: [ID!], $input: AgentRequestMutationInputArg!) { update_AgentRequest(docID: $docID, input: $input) { _docID } }";
    for (i, req_id) in req_ids.iter().enumerate() {
        let msg_a = create_vars(
            &src, &agent_a_did, "AgentMessage",
            json!({
                "message_key": format!("authored:{req_id}:m{i}"), "request_doc_id": req_id,
                "session_doc_id": old_sess_a, "session_id": "sess-a", "node_did": nd,
                "requester_did": ow, "agent_did": ag_a, "creator_did": ag_a,
                "sequence": i + 1, "role": "assistant", "created_at": format!("2026-01-01T00:01:0{i}Z")
            }),
        )
        .await?;
        link_parent(
            &acp,
            &agent_a_did,
            &household_id,
            "sessions",
            &old_sess_a,
            "children",
            &msg_a,
        )
        .await?;
        let resp = src
            .execute_request(
                defra_node::QueryRequest::new(upd_req)
                    .with_identity(Some(fixture.owner.clone()))
                    .with_context(actor_context(ow))
                    .with_variables(json!({
                        "docID": [req_id],
                        "input": { "terminal_output": { "kind": "message", "message_doc_id": msg_a } }
                    })),
            )
            .await;
        assert!(
            !resp.has_errors(),
            "update_AgentRequest failed: {:?}",
            resp.errors
        );

        let msg_b = create_vars(
            &src,
            &agent_b_did,
            "AgentMessage",
            json!({
                "message_key": format!("k-b-{i}"), "session_doc_id": old_sess_b,
                "session_id": "sess-b", "node_did": nd, "requester_did": ow,
                "agent_did": ag_b, "creator_did": ag_b, "sequence": i + 1,
                "role": "assistant", "created_at": format!("2026-01-01T00:02:0{i}Z")
            }),
        )
        .await?;
        link_parent(
            &acp,
            &agent_b_did,
            &household_id,
            "sessions",
            &old_sess_b,
            "children",
            &msg_b,
        )
        .await?;
    }

    let (total_blocks, referenced_count) = (75usize, 70usize);
    let large_payload = "x".repeat(220 * 1024);
    let mut manifest_blocks = Vec::with_capacity(referenced_count);
    for i in 0..total_blocks {
        let payload = if i < 3 {
            format!(r#"{{"index":{i},"blob":"{large_payload}"}}"#)
        } else {
            format!(r#"{{"index":{i},"text":"block-{i}"}}"#)
        };
        let byte_len = payload.len();
        let old_blk = create_vars(
            &src,
            &agent_a_did,
            "RenderedRequestBlock",
            json!({
                "session_doc_id": old_sess_a, "agent_did": ag_a,
                "content_key": format!("ck-batch-{i:03}"), "payload": payload,
                "byte_len": byte_len, "created_at": "2026-01-01T00:03:00Z"
            }),
        )
        .await?;
        link_parent(
            &acp,
            &agent_a_did,
            &household_id,
            "sessions",
            &old_sess_a,
            "children",
            &old_blk,
        )
        .await?;
        if i < referenced_count {
            let old_cid = payload_commit_cid(&src, &agent_a_did, &old_blk).await?;
            manifest_blocks.push(json!({
                "content_key": format!("ck-batch-{i:03}"),
                "doc_id": old_blk,
                "field_commit_cid": old_cid
            }));
        }
    }

    let old_rr = create_vars(
        &src,
        &agent_a_did,
        "RenderedRequest",
        json!({
            "capture_key": "cap-batch-1", "request_doc_id": old_req_root,
            "request_commit_cid": "old-cid", "request_id": "req-root",
            "session_id": "sess-a", "session_doc_id": old_sess_a, "node_did": nd,
            "requester_did": ow, "agent_did": ag_a, "capture_scope": "inference.0",
            "turn_index": 0, "attempt": 0, "capture_version": 1, "model_name": "test-m",
            "source": "anthropic",
            "request_json": serde_json::to_string(&json!({ "blocks": manifest_blocks }))?,
            "provenance_json": "{}", "created_at": "2026-01-01T00:04:00Z"
        }),
    )
    .await?;
    link_parent(
        &acp,
        &agent_a_did,
        &household_id,
        "sessions",
        &old_sess_a,
        "children",
        &old_rr,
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
            .expect("lineage 4 batch fixture must migrate");
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);
    drop(lock);

    let dst = open_encrypted_node(&fixture.data, &fixture.key, nd).await?;
    let target_household = HomePolicyIds::node_store().id(BuiltInPolicy::Household);

    let blocks_resp = exec_as(
        &dst,
        &agent_a_did,
        "{ RenderedRequestBlock { _docID content_key } }",
    )
    .await?;
    let block_rows =
        gents_protocol::graphql::graphql_rows_from_response(&blocks_resp, "RenderedRequestBlock");
    assert_eq!(block_rows.len(), total_blocks);

    let rr_resp = exec_as(
        &dst,
        &agent_a_did,
        "{ RenderedRequest { _docID request_json } }",
    )
    .await?;
    let rr_rows = gents_protocol::graphql::graphql_rows_from_response(&rr_resp, "RenderedRequest");
    assert_eq!(rr_rows.len(), 1);
    let parsed_manifest: Value =
        serde_json::from_str(rr_rows[0]["request_json"].as_str().unwrap())?;
    let migrated_entries = parsed_manifest["blocks"].as_array().unwrap();
    assert_eq!(migrated_entries.len(), referenced_count);
    for (idx, entry) in migrated_entries.iter().enumerate() {
        let new_blk_id = entry["doc_id"].as_str().unwrap();
        let actual_cid = payload_commit_cid(&dst, &agent_a_did, new_blk_id).await?;
        assert_eq!(
            entry["field_commit_cid"].as_str(),
            Some(actual_cid.as_str()),
            "block {idx} CID mismatch"
        );
    }

    let reqs_resp = exec_as(
        &dst,
        &fixture.owner,
        "{ AgentRequest { _docID request_id input terminal_output } }",
    )
    .await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&reqs_resp, "AgentRequest");
    let find_req = |rid: &str| {
        req_rows
            .iter()
            .find(|r| r["request_id"].as_str() == Some(rid))
            .unwrap()
    };
    let new_root = find_req("req-root")["_docID"].as_str().unwrap();
    let new_child = find_req("req-child")["_docID"].as_str().unwrap();
    assert_eq!(
        find_req("req-child")["input"]["queue"]["position"]["slot_request_doc_id"].as_str(),
        Some(new_root)
    );
    assert_eq!(
        find_req("req-child")["input"]["queue"]["position"]["replaces_request_doc_id"].as_str(),
        Some(new_root)
    );
    assert_eq!(
        find_req("req-grandchild")["input"]["queue"]["position"]["slot_request_doc_id"].as_str(),
        Some(new_root)
    );
    assert_eq!(
        find_req("req-grandchild")["input"]["queue"]["position"]["replaces_request_doc_id"]
            .as_str(),
        Some(new_child)
    );

    let msgs_a_resp = exec_as(&dst, &agent_a_did, "{ AgentMessage { _docID } }").await?;
    let msgs_a_rows =
        gents_protocol::graphql::graphql_rows_from_response(&msgs_a_resp, "AgentMessage");
    let msgs_a_ids: rapidhash::RapidHashSet<&str> = msgs_a_rows
        .iter()
        .filter_map(|r| r["_docID"].as_str())
        .collect();
    assert_eq!(msgs_a_ids.len(), 3);
    for rid in ["req-root", "req-child", "req-grandchild"] {
        assert!(msgs_a_ids.contains(
            find_req(rid)["terminal_output"]["message_doc_id"]
                .as_str()
                .unwrap()
        ));
    }
    let msgs_b_resp = exec_as(&dst, &agent_b_did, "{ AgentMessage { _docID } }").await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&msgs_b_resp, "AgentMessage").len(),
        3
    );

    let dst_acp = dst.document_acp();
    let rels = dst_acp
        .list_relationships(
            &agent_a_did,
            target_household,
            "children",
            block_rows[0]["_docID"].as_str().unwrap(),
        )
        .await?;
    assert!(rels.iter().any(|r| r.relation == "parent"));
    drop(dst_acp);

    dst.shutdown().await?;
    drop(dst);
    home::wait_for_engine_release(&fixture.data).await?;
    Ok(())
}

#[nuclei::test]
async fn create_gate_preflight_cache_still_refuses_unauthorized_actor_on_same_parent() -> TestResult
{
    let fixture = create_legacy_pre_governed_home(96, 4).await?;
    let outsider = create_actor_did(&fixture.home, "cached-parent-forger").await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();

    let src = open_legacy_node(&fixture).await?;
    let owner_ctx = actor_context(fixture.owner.as_str());
    for perm in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
    ] {
        src.add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), outsider.as_str())
            .await?;
    }

    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "CacheHome", enabled: true }}) {{ _docID }} }}"#),
    )
    .await?;
    let acp = src.document_acp();
    for rel in ["runtime_reader", "attestor", "tenant_creator"] {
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

    for (actor, tid) in [
        (&node_did, "valid-1"),
        (&node_did, "valid-2"),
        (&outsider, "forged-same-parent"),
    ] {
        let t_doc = create_vars(
            &src,
            actor,
            "Tenant",
            json!({
                "tenant_id": tid,
                "node_did": nd,
                "display_name": tid,
                "default_tenant": false,
                "created_at": "2026-01-01T00:00:00Z"
            }),
        )
        .await?;
        link_parent(
            &acp,
            actor,
            &household_id,
            "nodes",
            &old_node,
            "tenants",
            &t_doc,
        )
        .await?;
    }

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
        .expect_err("unauthorized outsider on cached parent must still be refused");
    assert!(
        err.to_string().contains("RefuseCreateGateDenied"),
        "got: {err}"
    );
    drop(lock);
    Ok(())
}
