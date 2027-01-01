use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::agent_identity::AgentIdentityBinding;
use gents_protocol::file_changes::{
    content_hash, FileEncoding, FilePermissions, StoredFileChange, StoredFileChanges,
    StoredFileImage, STORED_FILE_CHANGES_VERSION,
};
use gents_protocol::transcript::TranscriptFactRef;
use serde_json::json;

use super::legacy_fixtures::{legacy_rc8_household_policy_id, open_legacy_node};
use super::{create_as, exec_as, grant_agent_nac, grant_read_nac, FreshTestHome, TestResult};
use crate::graphql::{
    commit_holds_field, composite_commits_at, document_composite_version, mutation_documents,
    FIELD_COMMIT_SELECTION,
};
use crate::local::home;

pub(super) struct SeededLineage4 {
    pub(super) old_blk: String,
    pub(super) old_blk_payload_cid: String,
}

async fn exec_vars(
    node: &defra_node::Node,
    actor: &identity::Did,
    query: &str,
    variables: serde_json::Value,
) -> TestResult<serde_json::Value> {
    let request = defra_node::QueryRequest::new(query)
        .with_variables(variables)
        .with_identity(Some(actor.clone()))
        .with_context(super::actor_context(actor.as_str()));
    let response = node.execute_request(request).await;
    if response.has_errors() {
        return Err(format!("GraphQL errors for {actor}: {:?}", response.errors).into());
    }
    Ok(serde_json::json!({ "data": response.data }))
}

async fn create_vars(
    node: &defra_node::Node,
    actor: &identity::Did,
    col: &str,
    input: serde_json::Value,
) -> TestResult<String> {
    let q = format!(
        "mutation($input: {col}MutationInputArg!) {{ create_{col}(input: $input) {{ _docID }} }}"
    );
    let resp = exec_vars(node, actor, &q, json!({ "input": input })).await?;
    Ok(crate::graphql::created_doc_id(&resp, col)?)
}

pub(super) async fn seed_pre_governed_lineage4(
    fixture: &FreshTestHome,
    authorized_admin: &identity::Did,
    outsider: &identity::Did,
    agent_binding: &AgentIdentityBinding,
    agent_did: &identity::Did,
) -> TestResult<SeededLineage4> {
    let node_did = identity::Did::new(fixture.node.did())?;
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();
    let ag = agent_did.as_str();
    let household_id = legacy_rc8_household_policy_id();
    let household_id = household_id.as_str();

    let src = open_legacy_node(fixture).await?;
    grant_read_nac(&src, &fixture.owner, authorized_admin).await?;
    grant_read_nac(&src, &fixture.owner, outsider).await?;
    grant_agent_nac(&src, &fixture.owner, ag).await?;

    let _ = create_vars(
        &src,
        &fixture.owner,
        "MailboxItem",
        json!({ "item_id": "mb-1", "body": "retire-me" }),
    )
    .await?;
    let _ = create_vars(
        &src,
        &fixture.owner,
        "CustomPackNote",
        json!({ "note_key": "n-1", "title": "Pack", "body": "preserve" }),
    )
    .await?;

    let old_node = create_vars(
        &src,
        &fixture.owner,
        "Node",
        json!({ "node_did": nd, "display_name": "Mac Home", "enabled": true }),
    )
    .await?;
    let acp = src.document_acp();
    for (actor, rel) in [
        (authorized_admin, "administrator"),
        (&node_did, "runtime_reader"),
        (&node_did, "attestor"),
    ] {
        acp.add_actor_relationship(
            &fixture.owner,
            actor,
            household_id,
            "nodes",
            &old_node,
            rel,
            &[],
        )
        .await?;
    }

    let old_tenant = create_vars(&src, &node_did, "Tenant", json!({ "tenant_id": "t-1", "node_did": nd, "display_name": "Default", "default_tenant": true, "created_at": "2026-01-01T00:00:00Z" })).await?;
    acp.add_relationship(
        &node_did,
        acp::Subject::entity_set("nodes", &old_node, ""),
        household_id,
        "tenants",
        &old_tenant,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &node_did,
        &fixture.owner,
        household_id,
        "tenants",
        &old_tenant,
        "tenant_owner",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &node_did,
        &fixture.owner,
        household_id,
        "tenants",
        &old_tenant,
        "mailbox_recipient",
        &[],
    )
    .await?;
    let _ = create_vars(&src, &fixture.owner, "PackSecret", json!({ "secret_id": "sec-1", "node_did": nd, "tenant_id": "t-1", "pack_coordinate": "demo/pack", "secret": { "k": "v" } })).await?;
    let _ = create_vars(&src, &fixture.owner, "SourceWorkspace", json!({ "workspace_id": "ws-1", "node_did": nd, "tenant_id": "t-1", "kind": "pack", "display_name": "WS", "created_at": "2026-01-01T00:00:00Z" })).await?;
    let _ = create_vars(&src, &fixture.owner, "SourceFile", json!({ "workspace_id": "ws-1", "path": "main.rs", "created_at": "2026-01-01T00:00:00Z", "text": "fn main() {}" })).await?;

    let old_agent = create_vars(&src, &fixture.owner, "Agent", json!({ "agent_did": agent_binding.agent_did, "creation_nonce": agent_binding.creation_nonce, "node_did": nd, "display_name": "Engineer", "enabled": true })).await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node, ""),
        household_id,
        "agents",
        &old_agent,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        agent_did,
        household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;
    let _ = create_vars(&src, &fixture.owner, "IsolatedWorkspace", json!({ "workspace_id": "iso-1", "work_unit_id": "wu-1", "repository_id": "repo-1", "owner_node_did": nd, "writer_principal": ag, "lifecycle_state": "active" })).await?;

    let old_sess = create_vars(&src, &fixture.owner, "AgentSession", json!({ "session_id": "sess-1", "node_did": nd, "requester_did": ow, "agent_did": ag, "created_at": "2026-01-01T00:00:00Z" })).await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("agents", &old_agent, ""),
        household_id,
        "sessions",
        &old_sess,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        agent_did,
        household_id,
        "sessions",
        &old_sess,
        "working_agent",
        &[],
    )
    .await?;

    let old_cursor = create_vars(&src, agent_did, "ExternalImportCursor", json!({ "_filed_underID": old_sess, "cursor_key": "claude:1", "node_did": nd, "agent_did": ag, "source": "claude", "status": "imported" })).await?;
    acp.add_relationship(
        agent_did,
        acp::Subject::entity_set("agents", &old_agent, ""),
        household_id,
        "sessions",
        &old_cursor,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        agent_did,
        agent_did,
        household_id,
        "sessions",
        &old_cursor,
        "working_agent",
        &[],
    )
    .await?;

    let old_req1 = create_vars(&src, &fixture.owner, "AgentRequest", json!({
        "request_id": "req-1", "purpose": "normal", "node_did": nd, "requester_did": ow,
        "agent_did": ag, "session_id": "sess-1", "session_doc_id": old_sess, "agent_doc_id": old_agent,
        "retry_key": "rk-1", "content": "hello", "lifecycle_state": "completed", "created_at": "2026-01-01T00:00:01Z"
    })).await?;
    let budget_payload = format!("gents/request-retry-budget/v1\n{nd}\n{old_req1}\n3");
    let old_budget_sig = STANDARD.encode(fixture.node.sign(budget_payload.as_bytes()).await?);
    let _ = create_vars(&src, &node_did, "AgentRequestRetryBudget", json!({
        "request_doc_id": old_req1, "node_did": nd, "max_retries": 3, "signature": old_budget_sig
    })).await?;

    let old_tc = create_vars(
        &src,
        agent_did,
        "AgentToolCall",
        json!({
            "tool_call_key": "tc-1", "request_id": "req-1", "request_doc_id": old_req1,
            "session_id": "sess-1", "session_doc_id": old_sess, "agent_did": ag, "creator_did": ag,
            "node_did": nd, "requester_did": ow, "tool_name": "edit_file", "tool_call_id": "call-1",
            "status": "completed", "lifecycle_state": "completed"
        }),
    )
    .await?;
    let old_req2 = create_vars(&src, &fixture.owner, "AgentRequest", json!({
        "request_id": "req-2", "purpose": "normal", "node_did": nd, "requester_did": ow,
        "agent_did": ag, "session_id": "sess-1", "session_doc_id": old_sess, "agent_doc_id": old_agent,
        "caused_by_parent_request_doc_id": old_req1, "caused_by_parent_tool_call_doc_id": old_tc,
        "retry_key": "rk-2", "content": "follow-up", "lifecycle_state": "workspaceBindingPending",
        "execution_generation": "gen-7", "execution_lease_secs": 60,
        "execution_lease_expires_at": "2099-01-01T00:00:00Z", "created_at": "2026-01-01T00:00:02Z"
    })).await?;

    let msg_resp = exec_vars(
        &src,
        agent_did,
        "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID _version { cid height fieldName } } }",
        json!({ "input": {
            "message_key": format!("authored:{old_req1}:turn-1"), "session_id": "sess-1",
            "session_doc_id": old_sess, "agent_did": ag, "creator_did": ag, "node_did": nd,
            "requester_did": ow, "request_doc_id": old_req1, "sequence": 1, "role": "assistant",
            "blocks": [{ "type": "tool_result", "tool_call_doc_id": old_tc }], "created_at": "2026-01-01T00:00:03Z"
        }}),
    )
    .await?;
    let msg_created = mutation_documents(&msg_resp, "create_AgentMessage")?.unwrap_or_default();
    let old_msg = msg_created[0]["_docID"].as_str().unwrap().to_owned();
    let old_msg_cid = document_composite_version(&msg_created[0], "AgentMessage")?
        .unwrap()
        .cid;
    exec_as(
        &src,
        &fixture.owner,
        &format!(r#"mutation {{ update_AgentRequest(docID: "{old_req1}", input: {{ superseded_by_request_doc_id: "{old_req2}", terminal_output: {{ kind: "message", message_doc_id: "{old_msg}" }} }}) {{ _docID }} }}"#),
    )
    .await?;

    let _ = create_vars(&src, agent_did, "InferenceCall", json!({ "call_key": "ic-1", "session_id": "sess-1", "node_did": nd, "request_doc_id": old_req1, "model": "test-m", "created_at": "2026-01-01T00:00:04Z" })).await?;
    let fact_refs = vec![TranscriptFactRef {
        doc_id: old_msg,
        sequence: 1,
        commit_cid: old_msg_cid,
    }];
    let _ = create_vars(&src, agent_did, "CompactionEntry", json!({
        "compaction_key": "cmp-1", "session_id": "sess-1", "node_did": nd, "requester_did": ow,
        "request_id": "req-1", "request_doc_id": old_req1, "sequence": 1, "summary": "compacted",
        "source_message_versions": serde_json::to_value(&fact_refs)?, "created_at": "2026-01-01T00:00:05Z"
    })).await?;

    let old_blk = create_vars(
        &src,
        agent_did,
        "RenderedRequestBlock",
        json!({
            "session_doc_id": old_sess, "agent_did": ag, "content_key": "ck-1",
            "payload": "rendered prompt block", "byte_len": 21, "created_at": "2026-01-01T00:00:05Z"
        }),
    )
    .await?;
    let blk_commits = exec_as(
        &src,
        agent_did,
        &format!(r#"query {{ _commits(docID: "{old_blk}") {{ {FIELD_COMMIT_SELECTION} }} }}"#),
    )
    .await?;
    let old_blk_payload_cid = blk_commits
        .pointer("/data/_commits")
        .and_then(serde_json::Value::as_array)
        .unwrap()
        .iter()
        .find(|v| commit_holds_field(v, "payload"))
        .and_then(|v| v["cid"].as_str())
        .unwrap()
        .to_owned();
    let rendered_manifest =
        json!({ "blocks": [{ "doc_id": old_blk, "field_commit_cid": old_blk_payload_cid }] })
            .to_string();
    let _ = create_vars(&src, agent_did, "RenderedRequest", json!({
        "capture_key": "cap-1", "request_doc_id": old_req1, "request_commit_cid": "old-cid",
        "request_id": "req-1", "session_id": "sess-1", "session_doc_id": old_sess, "node_did": nd,
        "requester_did": ow, "agent_did": ag, "capture_scope": "inference.0", "turn_index": 0,
        "attempt": 0, "capture_version": 1, "model_name": "test-m", "source": "anthropic",
        "request_json": rendered_manifest, "provenance_json": "{}", "created_at": "2026-01-01T00:00:06Z"
    })).await?;

    let tfc_v1 = create_as(&src, agent_did, "ToolFileContent", &format!(
        r#"mutation {{ create_ToolFileContent(input: {{ node_did: "{nd}", session_id: "sess-1", tool_call_doc_id: "{old_tc}", requester_did: "{ow}", root: "/repo", path: "a.txt", text: "v1-text" }}) {{ _docID }} }}"#
    )).await?;
    exec_as(&src, agent_did, &format!(r#"mutation {{ update_ToolFileContent(docID: "{tfc_v1}", input: {{ text: "v2-text" }}) {{ _docID }} }}"#)).await?;
    let commits_resp = exec_as(
        &src,
        agent_did,
        &format!(r#"query {{ _commits(docID: "{tfc_v1}") {{ cid height fieldName }} }}"#),
    )
    .await?;
    let mut tfc_commits = composite_commits_at(commits_resp.pointer("/data/_commits"), "_commits")?;
    tfc_commits.sort_by_key(|c| c.height);
    assert_eq!(tfc_commits.len(), 2);
    let perms = FilePermissions {
        readonly: false,
        unix_mode: Some(0o644),
    };
    let stored_changes = StoredFileChanges {
        version: STORED_FILE_CHANGES_VERSION,
        tool_call_doc_id: old_tc.clone(),
        changes: vec![StoredFileChange {
            root: "/repo".to_owned(),
            path: "a.txt".to_owned(),
            content_doc_id: Some(tfc_v1),
            before: StoredFileImage::File {
                content_hash: content_hash(b"v1-text"),
                version: tfc_commits[0].cid.clone(),
                encoding: FileEncoding::Text,
                permissions: perms.clone(),
                links: Some(1),
            },
            after: StoredFileImage::File {
                content_hash: content_hash(b"v2-text"),
                version: tfc_commits[1].cid.clone(),
                encoding: FileEncoding::Text,
                permissions: perms,
                links: Some(1),
            },
        }],
    };
    let _ = create_vars(&src, agent_did, "ToolFileChange", json!({
        "tool_call_doc_id": old_tc, "request_doc_id": old_req1, "node_did": nd, "session_id": "sess-1",
        "requester_did": ow, "file_changes": serde_json::to_value(&stored_changes)?
    })).await?;

    let _ = create_vars(&src, &node_did, "OwedDelivery", json!({
        "delivery_key": "od-1", "node_did": nd, "point": "request_terminal", "plugin": "demo",
        "subject_kind": "AgentRequest", "subject_id": "req-1", "subject_doc_id": old_req1,
        "subject_node_did": nd, "actor_did": ow, "runner_did": ag, "terminal_state": "completed",
        "occurred_at": "2026-01-01T00:00:07Z", "settlement": "pending", "created_at": "2026-01-01T00:00:07Z"
    })).await?;
    let _ = create_vars(&src, &fixture.owner, "Trigger", json!({ "trigger_id": "trig-1", "node_did": nd, "tenant_id": "t-1", "display_name": "T1", "enabled": true })).await?;
    let _ = create_vars(&src, agent_did, "TriggerFire", json!({
        "fire_key": "fk-1", "owner_did": nd, "trigger_id": "trig-1", "source_collection": "AgentRequest",
        "source_doc_id": old_req1, "request_id": "req-1", "session_id": "sess-1", "actor_did": ag,
        "fire_sequence": 1, "created_at": "2026-01-01T00:00:08Z"
    })).await?;
    let _ = create_vars(&src, agent_did, "FireOutcome", json!({
        "handoff_id": "ho-1", "fire_key": "fk-1", "owner_did": nd, "trigger_id": "trig-1",
        "source_collection": "AgentRequest", "source_doc_id": old_req1, "request_id": "req-1",
        "session_id": "sess-1", "terminal_state": "completed", "created_at": "2026-01-01T00:00:09Z"
    })).await?;
    let _ = create_vars(&src, agent_did, "EventGroupState", json!({
        "group_key": "eg-1", "node_did": nd, "consumer": { "agent_doc_id": old_agent },
        "correlation": "c-1", "consumer_config_key": "k-1", "first_seen_at": "2026-01-01T00:00:10Z"
    })).await?;
    let _ = create_vars(
        &src,
        &fixture.owner,
        "EventSourceCursor",
        json!({
            "cursor_key": "ec-1", "owner_did": nd, "consumer": { "trigger_id": "trig-1" },
            "source_collection": "AgentRequest", "after": "999999"
        }),
    )
    .await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;
    Ok(SeededLineage4 {
        old_blk,
        old_blk_payload_cid,
    })
}
