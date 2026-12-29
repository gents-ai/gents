use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::super::*;
use super::{
    create_actor_did, create_as, create_fresh_1_0_home, exec_as, grant_agent_nac, grant_read_nac,
    open_encrypted_node, stamp_legacy_lineage, TestResult,
};
use crate::identity::{provision_agent_identity, resolve_agent_identity};
use crate::local::backend_protection::{ProtectedBackendStore, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

#[nuclei::test]
async fn real_lineage_4_local_home_migrates_to_lineage_7_preserving_docs_identities_and_acp(
) -> TestResult {
    let fixture = create_fresh_1_0_home(81).await?;
    let authorized_admin = create_actor_did(&fixture.home, "admin").await?;
    let outsider = create_actor_did(&fixture.home, "outsider").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let ids = HomePolicyIds::node_store();
    let household_id = ids.id(BuiltInPolicy::Household);

    let src = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    grant_read_nac(&src, &fixture.owner, &authorized_admin).await?;
    grant_read_nac(&src, &fixture.owner, &outsider).await?;
    grant_agent_nac(&src, &fixture.owner, agent_did.as_str()).await?;

    src.add_collection(&ids.render(
        r#"type MailboxItem @policy(id: "$household", resource: "configuration") {
            item_id: String
            body: String
        }"#,
    ))
    .await?;
    let _mailbox_doc = create_as(
        &src,
        &fixture.owner,
        "MailboxItem",
        r#"mutation { create_MailboxItem(input: { item_id: "mb-1", body: "retire-me" }) { _docID } }"#,
    )
    .await?;

    let old_node_doc = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Mac Home", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    let old_agent_doc = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{}", creation_nonce: "{}", node_did: "{}", display_name: "Engineer", enabled: true }}) {{ _docID }} }}"#,
            agent_binding.agent_did,
            agent_binding.creation_nonce,
            fixture.node.did()
        ),
    )
    .await?;

    let acp = src.document_acp();
    acp.add_actor_relationship(
        &fixture.owner,
        &authorized_admin,
        household_id,
        "nodes",
        &old_node_doc,
        "administrator",
        &[],
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node_doc, ""),
        household_id,
        "agents",
        &old_agent_doc,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        household_id,
        "agents",
        &old_agent_doc,
        "executor",
        &[],
    )
    .await?;

    let old_session_doc = create_as(
        &src,
        &fixture.owner,
        "AgentSession",
        &format!(
            r#"mutation {{ create_AgentSession(input: {{ _agentID: "{}", session_id: "sess-1", node_did: "{}", requester_did: "{}", agent_did: "{}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            old_agent_doc,
            fixture.node.did(),
            fixture.owner,
            agent_did
        ),
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        household_id,
        "sessions",
        &old_session_doc,
        "working_agent",
        &[],
    )
    .await?;

    let _old_cursor = create_as(
        &src,
        &agent_did,
        "ExternalImportCursor",
        &format!(
            r#"mutation {{ create_ExternalImportCursor(input: {{ _agentID: "{}", cursor_key: "claude:1", node_did: "{}", agent_did: "{}", source: "claude", status: "imported" }}) {{ _docID }} }}"#,
            old_agent_doc,
            fixture.node.did(),
            agent_did
        ),
    )
    .await?;

    let old_req1 = create_as(
        &src,
        &fixture.owner,
        "AgentRequest",
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{ _filed_underID: "{}", request_id: "req-1", purpose: "chat", node_did: "{}", requester_did: "{}", agent_did: "{}", session_id: "sess-1", session_doc_id: "{}", agent_doc_id: "{}", retry_key: "rk-1", content: "hello", lifecycle_state: "completed", created_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#,
            old_session_doc,
            fixture.node.did(),
            fixture.owner,
            agent_did,
            old_session_doc,
            old_agent_doc
        ),
    )
    .await?;
    let old_tc = create_as(
        &src,
        &agent_did,
        "AgentToolCall",
        &format!(
            r#"mutation {{ create_AgentToolCall(input: {{ _filed_underID: "{}", tool_call_key: "tc-1", request_id: "req-1", request_doc_id: "{}", session_id: "sess-1", session_doc_id: "{}", agent_did: "{}", creator_did: "{}", node_did: "{}", requester_did: "{}", tool_name: "read_file", tool_call_id: "call-1", status: "completed", lifecycle_state: "completed" }}) {{ _docID }} }}"#,
            old_session_doc,
            old_req1,
            old_session_doc,
            agent_did,
            agent_did,
            fixture.node.did(),
            fixture.owner
        ),
    )
    .await?;
    let old_req2 = create_as(
        &src,
        &fixture.owner,
        "AgentRequest",
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{ _filed_underID: "{}", request_id: "req-2", purpose: "chat", node_did: "{}", requester_did: "{}", agent_did: "{}", session_id: "sess-1", session_doc_id: "{}", agent_doc_id: "{}", caused_by_parent_request_doc_id: "{}", caused_by_parent_tool_call_doc_id: "{}", retry_key: "rk-2", content: "follow-up", lifecycle_state: "processing", execution_generation: "gen-7", execution_lease_secs: 60, execution_lease_expires_at: "2099-01-01T00:00:00Z", created_at: "2026-01-01T00:00:02Z" }}) {{ _docID }} }}"#,
            old_session_doc,
            fixture.node.did(),
            fixture.owner,
            agent_did,
            old_session_doc,
            old_agent_doc,
            old_req1,
            old_tc
        ),
    )
    .await?;
    let old_msg = create_as(
        &src,
        &agent_did,
        "AgentMessage",
        &format!(
            r#"mutation {{ create_AgentMessage(input: {{ _filed_underID: "{}", message_key: "msg-1", session_id: "sess-1", session_doc_id: "{}", agent_did: "{}", creator_did: "{}", node_did: "{}", requester_did: "{}", request_doc_id: "{}", sequence: 1, role: "assistant", blocks: [{{ type: "tool_result", tool_call_doc_id: "{}" }}], created_at: "2026-01-01T00:00:03Z" }}) {{ _docID }} }}"#,
            old_session_doc,
            old_session_doc,
            agent_did,
            agent_did,
            fixture.node.did(),
            fixture.owner,
            old_req1,
            old_tc
        ),
    )
    .await?;

    let update_req1 = format!(
        r#"mutation {{ update_AgentRequest(docID: "{}", input: {{ superseded_by_request_doc_id: "{}", terminal_output: {{ message: {{ message_doc_id: "{}" }} }} }}) {{ _docID }} }}"#,
        old_req1, old_req2, old_msg
    );
    exec_as(&src, &fixture.owner, &update_req1).await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    stamp_legacy_lineage(&fixture.data, &fixture.key, 4, 1, true).await?;

    assert!(home_admits_automatic_migration(&fixture.home));
    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let report =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::AutomaticOnStart, &ctx)
            .await?
            .expect("migration report");

    assert_eq!(report.from_lineage, 4);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.from_contract, 1);
    assert_eq!(report.to_contract, u64::from(STORE_CONTRACT_VERSION));
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);
    assert!(report.phase2_patches_applied >= 1);
    assert!(retired_path(&fixture.data).exists());

    let preflight = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock)
        .await?
        .check_compatibility(&fixture.key, None)
        .await?
        .preflight(&fixture.key, &fixture.node, DocumentAcp::Local)
        .await?;
    drop(preflight);
    assert!(!retired_path(&fixture.data).exists());
    assert!(load_journal(&fixture.data)?.is_none());

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    assert!(promoted.get_collection("MailboxItem")?.is_none());

    let agents = exec_as(
        &promoted,
        &fixture.owner,
        "{ Agent { _docID agent_did creation_nonce } }",
    )
    .await?;
    let agent_rows = gents_protocol::graphql::graphql_rows_from_response(&agents, "Agent");
    assert_eq!(agent_rows.len(), 1);
    assert_eq!(agent_rows[0]["agent_did"], agent_binding.agent_did);
    let new_agent_id = agent_rows[0]["_docID"].as_str().unwrap();
    assert_eq!(
        resolve_agent_identity(fixture.node.as_ref(), &agent_binding)?.did(),
        agent_binding.agent_did
    );

    let cursors = exec_as(
        &promoted,
        &fixture.owner,
        "{ ExternalImportCursor { cursor_key _agentID } }",
    )
    .await?;
    let cursor_rows =
        gents_protocol::graphql::graphql_rows_from_response(&cursors, "ExternalImportCursor");
    assert_eq!(cursor_rows.len(), 1);
    assert_eq!(cursor_rows[0]["_agentID"], new_agent_id);

    let reqs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentRequest { _docID request_id lifecycle_state superseded_by_request_doc_id caused_by_parent_request_doc_id caused_by_parent_tool_call_doc_id terminal_output execution_generation execution_lease_secs } }",
    )
    .await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&reqs, "AgentRequest");
    assert_eq!(req_rows.len(), 2);
    let r1 = req_rows
        .iter()
        .find(|r| r["request_id"] == "req-1")
        .unwrap();
    let r2 = req_rows
        .iter()
        .find(|r| r["request_id"] == "req-2")
        .unwrap();
    let r1_id = r1["_docID"].as_str().unwrap();
    let r2_id = r2["_docID"].as_str().unwrap();

    let tcs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentToolCall { _docID request_doc_id } }",
    )
    .await?;
    let tc_rows = gents_protocol::graphql::graphql_rows_from_response(&tcs, "AgentToolCall");
    assert_eq!(tc_rows.len(), 1);
    let new_tc_id = tc_rows[0]["_docID"].as_str().unwrap();
    assert_eq!(tc_rows[0]["request_doc_id"], r1_id);

    let msgs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentMessage { _docID request_doc_id blocks } }",
    )
    .await?;
    let msg_rows = gents_protocol::graphql::graphql_rows_from_response(&msgs, "AgentMessage");
    assert_eq!(msg_rows.len(), 1);
    let new_msg_id = msg_rows[0]["_docID"].as_str().unwrap();
    assert_eq!(msg_rows[0]["request_doc_id"], r1_id);
    assert_eq!(msg_rows[0]["blocks"][0]["tool_call_doc_id"], new_tc_id);

    assert_eq!(r1["lifecycle_state"], "completed");
    assert_eq!(r1["superseded_by_request_doc_id"], r2_id);
    assert_eq!(
        r1["terminal_output"]["message"]["message_doc_id"],
        new_msg_id
    );

    assert_eq!(r2["lifecycle_state"], "interrupted");
    assert!(r2["execution_generation"].is_null());
    assert!(r2["execution_lease_secs"].is_null());
    assert_eq!(r2["caused_by_parent_request_doc_id"], r1_id);
    assert_eq!(r2["caused_by_parent_tool_call_doc_id"], new_tc_id);

    let admin_view = exec_as(&promoted, &authorized_admin, "{ Agent { display_name } }").await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&admin_view, "Agent").len(),
        1
    );
    grant_read_nac(&promoted, &fixture.owner, &outsider).await?;
    let outsider_view = exec_as(&promoted, &outsider, "{ Agent { display_name } }").await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&outsider_view, "Agent").len(),
        0
    );

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
