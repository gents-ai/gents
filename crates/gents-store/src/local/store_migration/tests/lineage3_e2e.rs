use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::request_input::{AttachmentKey, AttachmentReference};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::super::*;
use super::{
    create_as, create_fresh_1_0_home, exec_as, grant_agent_nac, open_encrypted_node,
    stamp_legacy_lineage, TestResult,
};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::{ProtectedBackendStore, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

#[nuclei::test]
async fn real_lineage_3_local_home_extracts_deduplicated_inline_attachments() -> TestResult {
    let fixture = create_fresh_1_0_home(83).await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let ids = HomePolicyIds::node_store();
    let household_id = ids.id(BuiltInPolicy::Household);

    let payload_a = b"shared-image-bytes-for-dedup";
    let payload_b = b"unique-message-doc-bytes";
    let key_a = AttachmentKey::of(payload_a);
    let key_b = AttachmentKey::of(payload_b);
    let b64_a = STANDARD.encode(payload_a);
    let b64_b = STANDARD.encode(payload_b);

    let src = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    grant_agent_nac(&src, &fixture.owner, agent_did.as_str()).await?;

    let old_node_doc = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Studio 1", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    let old_agent_doc = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{}", creation_nonce: "{}", node_did: "{}", display_name: "Studio Agent", enabled: true }}) {{ _docID }} }}"#,
            agent_binding.agent_did,
            agent_binding.creation_nonce,
            fixture.node.did()
        ),
    )
    .await?;
    let acp = src.document_acp();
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
            r#"mutation {{ create_AgentSession(input: {{ _agentID: "{}", session_id: "s3", node_did: "{}", requester_did: "{}", agent_did: "{}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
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

    let old_req = create_as(
        &src,
        &fixture.owner,
        "AgentRequest",
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{ _filed_underID: "{}", request_id: "r3-1", purpose: "chat", node_did: "{}", requester_did: "{}", agent_did: "{}", session_id: "s3", session_doc_id: "{}", agent_doc_id: "{}", retry_key: "rk3-1", content: "see file", input: {{ attachments: [{{ name: "a.txt", mediaType: "text/plain", data: "{}" }}, {{ name: "a-dup.txt", mediaType: "text/plain", data: "{}" }}] }}, lifecycle_state: "completed", created_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#,
            old_session_doc,
            fixture.node.did(),
            fixture.owner,
            agent_did,
            old_session_doc,
            old_agent_doc,
            b64_a,
            b64_a
        ),
    )
    .await?;

    let _old_msg = create_as(
        &src,
        &agent_did,
        "AgentMessage",
        &format!(
            r#"mutation {{ create_AgentMessage(input: {{ _filed_underID: "{}", message_key: "m3-1", session_id: "s3", session_doc_id: "{}", agent_did: "{}", creator_did: "{}", node_did: "{}", requester_did: "{}", request_doc_id: "{}", sequence: 1, role: "user", blocks: [{{ type: "image", data: {{ type: "base64", data: "{}" }} }}, {{ type: "document", data: {{ Base64: "{}" }} }}], created_at: "2026-01-01T00:00:02Z" }}) {{ _docID }} }}"#,
            old_session_doc,
            old_session_doc,
            agent_did,
            agent_did,
            fixture.node.did(),
            fixture.owner,
            old_req,
            b64_a,
            b64_b
        ),
    )
    .await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    stamp_legacy_lineage(&fixture.data, &fixture.key, 3, 1, true).await?;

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
            .expect("v3 migration report");
    assert_eq!(report.from_lineage, 3);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.extracted_attachments, 2);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let preflight = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock)
        .await?
        .check_compatibility(&fixture.key, None)
        .await?
        .preflight(&fixture.key, &fixture.node, DocumentAcp::Local)
        .await?;
    drop(preflight);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let atts = exec_as(
        &promoted,
        &fixture.owner,
        "{ Attachment { digest size data _filed_underID } }",
    )
    .await?;
    let att_rows = gents_protocol::graphql::graphql_rows_from_response(&atts, "Attachment");
    assert_eq!(att_rows.len(), 2);
    assert!(att_rows
        .iter()
        .any(|r| r["digest"] == key_a.digest && r["data"] == b64_a));
    assert!(att_rows
        .iter()
        .any(|r| r["digest"] == key_b.digest && r["data"] == b64_b));

    let reqs = exec_as(&promoted, &fixture.owner, "{ AgentRequest { input } }").await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&reqs, "AgentRequest");
    let refs: Vec<AttachmentReference> =
        serde_json::from_value(req_rows[0]["input"]["attachments"].clone())?;
    assert_eq!(refs.len(), 2);
    assert_eq!(refs[0].digest, key_a.digest);
    assert_eq!(refs[1].digest, key_a.digest);

    let msgs = exec_as(&promoted, &fixture.owner, "{ AgentMessage { blocks } }").await?;
    let msg_rows = gents_protocol::graphql::graphql_rows_from_response(&msgs, "AgentMessage");
    assert_eq!(msg_rows[0]["blocks"][0]["data"]["type"], "url");
    assert_eq!(msg_rows[0]["blocks"][0]["data"]["data"], key_a.url());
    assert_eq!(msg_rows[0]["blocks"][1]["data"]["Url"], key_b.url());

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
