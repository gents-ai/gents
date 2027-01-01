use std::sync::Arc;

use serde_json::{json, Value};

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{actor_context, exec_as, grant_agent_nac, open_encrypted_node, TestResult};
use crate::graphql::{commit_holds_field, escape_graphql_string, FIELD_COMMIT_SELECTION};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;

async fn create_batch(
    node: &defra_node::Node,
    actor: &identity::Did,
    col: &str,
    inputs: Vec<Value>,
) -> TestResult<Vec<String>> {
    let q = format!(
        "mutation($inputs: [{col}MutationInputArg!]!) {{ create_{col}(input: $inputs) {{ _docID }} }}"
    );
    let request = defra_node::QueryRequest::new(&q)
        .with_identity(Some(actor.clone()))
        .with_context(actor_context(actor.as_str()))
        .with_variables(json!({ "inputs": inputs }));
    let response = node.execute_request(request).await;
    if response.has_errors() {
        return Err(format!("GraphQL errors for {actor}: {:?}", response.errors).into());
    }
    let payload = json!({ "data": response.data });
    let rows =
        crate::graphql::mutation_documents(&payload, &format!("create_{col}"))?.unwrap_or_default();
    Ok(rows
        .iter()
        .map(|r| r["_docID"].as_str().unwrap().to_owned())
        .collect())
}

async fn link_rel(
    acp: &Arc<dyn acp::DocumentACP>,
    actor: &identity::Did,
    household_id: &str,
    parent: (&str, &str),
    child: (&str, &str),
    relation: &str,
) -> TestResult {
    acp.add_relationship(
        actor,
        acp::Subject::entity_set(parent.0, parent.1, ""),
        household_id,
        child.0,
        child.1,
        relation,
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
    let q = format!(
        r#"query {{ _commits(docID: "{}") {{ {FIELD_COMMIT_SELECTION} }} }}"#,
        escape_graphql_string(doc_id)
    );
    let resp = exec_as(node, actor, &q).await?;
    resp.pointer("/data/_commits")
        .and_then(Value::as_array)
        .and_then(|rows| {
            rows.iter()
                .find(|v| commit_holds_field(v, "payload"))
                .and_then(|v| v.get("cid").and_then(Value::as_str))
        })
        .map(str::to_owned)
        .ok_or_else(|| format!("missing payload commit CID for {doc_id}").into())
}

#[nuclei::test]
async fn concurrent_export_and_multi_batch_phase1_waves_preserve_counts_cids_and_causal_barriers(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(99, 4).await?;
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

    let old_node = create_batch(
        &src,
        &fixture.owner,
        "Node",
        vec![json!({ "node_did": nd, "display_name": "WaveHome", "enabled": true })],
    )
    .await?
    .pop()
    .unwrap();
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

    let old_agent = create_batch(
        &src,
        &fixture.owner,
        "Agent",
        vec![json!({
            "node_did": nd,
            "agent_did": ag,
            "creation_nonce": agent_binding.creation_nonce,
            "display_name": "wave-agent",
            "enabled": true,
        })],
    )
    .await?
    .pop()
    .unwrap();
    link_rel(
        &acp,
        &fixture.owner,
        &household_id,
        ("nodes", &old_node),
        ("agents", &old_agent),
        "parent",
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

    let old_session = create_batch(
        &src,
        &fixture.owner,
        "AgentSession",
        vec![json!({
            "node_did": nd,
            "agent_did": ag,
            "requester_did": ow,
            "session_id": "sess-wave",
            "created_at": "2026-01-01T00:00:00Z",
        })],
    )
    .await?
    .pop()
    .unwrap();
    link_rel(
        &acp,
        &fixture.owner,
        &household_id,
        ("agents", &old_agent),
        ("sessions", &old_session),
        "parent",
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

    let block_count = 200usize;
    let block_inputs: Vec<Value> = (0..block_count)
        .map(|i| {
            let payload = format!("wave-block-payload-{i:04}");
            json!({
                "session_doc_id": old_session,
                "agent_did": ag,
                "content_key": format!("wk-{i:04}"),
                "payload": payload,
                "byte_len": payload.len(),
                "created_at": "2026-01-01T00:00:01Z",
            })
        })
        .collect();
    let old_blocks = create_batch(&src, &agent_did, "RenderedRequestBlock", block_inputs).await?;
    for id in &old_blocks {
        link_rel(
            &acp,
            &agent_did,
            &household_id,
            ("sessions", &old_session),
            ("children", id),
            "parent",
        )
        .await?;
    }

    let req_count = 140usize;
    let req_inputs: Vec<Value> = (0..req_count)
        .map(|i| {
            json!({
                "session_doc_id": old_session,
                "agent_doc_id": old_agent,
                "request_id": format!("wave-req-{i:04}"),
                "node_did": nd,
                "agent_did": ag,
                "requester_did": ow,
                "session_id": "sess-wave",
                "purpose": "normal",
                "content": format!("msg {i}"),
                "lifecycle_state": "completed",
                "created_at": "2026-01-01T00:01:00Z",
            })
        })
        .collect();
    let old_reqs = create_batch(&src, &fixture.owner, "AgentRequest", req_inputs).await?;
    for id in &old_reqs {
        link_rel(
            &acp,
            &fixture.owner,
            &household_id,
            ("agents", &old_agent),
            ("delivered_requests", id),
            "parent",
        )
        .await?;
        link_rel(
            &acp,
            &fixture.owner,
            &household_id,
            ("sessions", &old_session),
            ("delivered_requests", id),
            "session",
        )
        .await?;
    }

    let mut parent_req = old_reqs[0].clone();
    for hop in 0..3 {
        let child_req = create_batch(
            &src,
            &fixture.owner,
            "AgentRequest",
            vec![json!({
                "session_doc_id": old_session,
                "agent_doc_id": old_agent,
                "request_id": format!("wave-chain-{hop}"),
                "node_did": nd,
                "agent_did": ag,
                "requester_did": ow,
                "session_id": "sess-wave",
                "purpose": "normal",
                "content": format!("hop {hop}"),
                "lifecycle_state": "completed",
                "caused_by_parent_request_doc_id": parent_req,
                "created_at": "2026-01-01T00:01:05Z",
            })],
        )
        .await?
        .pop()
        .unwrap();
        link_rel(
            &acp,
            &fixture.owner,
            &household_id,
            ("agents", &old_agent),
            ("delivered_requests", &child_req),
            "parent",
        )
        .await?;
        link_rel(
            &acp,
            &fixture.owner,
            &household_id,
            ("sessions", &old_session),
            ("delivered_requests", &child_req),
            "session",
        )
        .await?;
        parent_req = child_req;
    }

    let seg_count = 200usize;
    let seg_inputs: Vec<Value> = (0..seg_count)
        .map(|i| {
            json!({
                "node_did": nd,
                "session_id": "sess-wave",
                "request_doc_id": old_reqs[i % req_count],
                "source": { "kind": "authored", "key": format!("s-{i:04}") },
                "source_key": format!("authored:s-{i:04}"),
                "ordinal": i as i64,
                "payload": format!("seg-payload-{i:04}"),
                "created_at": "2026-01-01T00:02:00Z",
            })
        })
        .collect();
    let old_segs = create_batch(&src, &agent_did, "AgentOutputSegment", seg_inputs).await?;
    for id in &old_segs {
        link_rel(
            &acp,
            &agent_did,
            &household_id,
            ("sessions", &old_session),
            ("children", id),
            "parent",
        )
        .await?;
    }

    let pinned_indices = [0usize, 63, 64, 128, 199];
    let mut manifest_entries = Vec::new();
    for idx in pinned_indices {
        let old_id = &old_blocks[idx];
        let old_cid = payload_commit_cid(&src, &fixture.owner, old_id).await?;
        manifest_entries.push(json!({ "doc_id": old_id, "field_commit_cid": old_cid }));
    }
    let old_rendered = create_batch(
        &src,
        &agent_did,
        "RenderedRequest",
        vec![json!({
            "capture_key": "wave-cap-1",
            "request_doc_id": old_reqs[0],
            "request_id": "wave-req-0000",
            "session_id": "sess-wave",
            "session_doc_id": old_session,
            "node_did": nd,
            "requester_did": ow,
            "agent_did": ag,
            "capture_scope": "turn",
            "turn_index": 0,
            "attempt": 0,
            "capture_version": 1,
            "model_name": "test-model",
            "source": "openai_responses",
            "request_json": serde_json::to_string(&json!({ "blocks": manifest_entries }))?,
            "created_at": "2026-01-01T00:02:05Z",
        })],
    )
    .await?
    .pop()
    .unwrap();
    link_rel(
        &acp,
        &agent_did,
        &household_id,
        ("sessions", &old_session),
        ("children", &old_rendered),
        "parent",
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
    let blk_count = exec_as(&dst, &fixture.owner, "{ COUNT(RenderedRequestBlock: {}) }").await?;
    assert_eq!(blk_count["data"]["COUNT"], block_count);
    let seg_cnt = exec_as(&dst, &fixture.owner, "{ COUNT(AgentOutputSegment: {}) }").await?;
    assert_eq!(seg_cnt["data"]["COUNT"], seg_count);
    let req_cnt = exec_as(&dst, &fixture.owner, "{ COUNT(AgentRequest: {}) }").await?;
    assert_eq!(req_cnt["data"]["COUNT"], req_count + 3);

    let chain_resp = exec_as(
        &dst,
        &fixture.owner,
        r#"{ AgentRequest(filter: { request_id: { _in: ["wave-req-0000", "wave-chain-0", "wave-chain-1", "wave-chain-2"] } }) { _docID request_id caused_by_parent_request_doc_id } }"#,
    )
    .await?;
    let rows = chain_resp["data"]["AgentRequest"].as_array().unwrap();
    let by_req_id = |rid: &str| rows.iter().find(|r| r["request_id"] == rid).unwrap();
    assert_eq!(
        by_req_id("wave-chain-0")["caused_by_parent_request_doc_id"],
        by_req_id("wave-req-0000")["_docID"]
    );
    assert_eq!(
        by_req_id("wave-chain-1")["caused_by_parent_request_doc_id"],
        by_req_id("wave-chain-0")["_docID"]
    );
    assert_eq!(
        by_req_id("wave-chain-2")["caused_by_parent_request_doc_id"],
        by_req_id("wave-chain-1")["_docID"]
    );

    let rendered_resp =
        exec_as(&dst, &fixture.owner, "{ RenderedRequest { request_json } }").await?;
    let manifest: Value = serde_json::from_str(
        rendered_resp["data"]["RenderedRequest"][0]["request_json"]
            .as_str()
            .unwrap(),
    )?;
    for entry in manifest["blocks"].as_array().unwrap() {
        let new_id = entry["doc_id"].as_str().unwrap();
        let new_cid = entry["field_commit_cid"].as_str().unwrap();
        let actual_cid = payload_commit_cid(&dst, &fixture.owner, new_id).await?;
        assert_eq!(new_cid, actual_cid);
    }

    dst.shutdown().await?;
    drop(dst);
    home::wait_for_engine_release(&fixture.data).await?;
    Ok(())
}
