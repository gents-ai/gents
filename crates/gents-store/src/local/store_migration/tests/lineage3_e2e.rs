use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::message::DocumentSourceKind;
use gents_protocol::output::{
    MediaBlock, MediaData, MediaKind, MessageBlock, OutputOutcome, OutputSource, OutputWriter,
    PayloadRef, SegmentRun, SourceClose, StreamDeclaration, StreamPayload, TerminalOutput,
};
use gents_protocol::request_input::{AttachmentKey, RequestInput};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde_json::json;

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{create_as, exec_as, grant_agent_nac, open_encrypted_node, TestResult};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::{ProtectedBackendStore, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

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

#[nuclei::test]
async fn real_pre_governed_lineage_3_home_extracts_both_media_formats_and_preserves_pack_data(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(83, 3).await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let legacy_household_id = legacy_rc8_household_policy_id();
    let household_id = legacy_household_id.as_str();
    let node_did = identity::Did::new(fixture.node.did())?;

    let payload_a = b"rc8-persisted-media-payload-bytes";
    let payload_b = b"rc8-document-source-kind-bytes";
    let key_a = AttachmentKey::of(payload_a);
    let key_b = AttachmentKey::of(payload_b);
    let b64_a = STANDARD.encode(payload_a);
    let b64_b = STANDARD.encode(payload_b);

    let src = open_legacy_node(&fixture).await?;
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
    for rel in ["runtime_reader", "attestor"] {
        acp.add_actor_relationship(
            &fixture.owner,
            &node_did,
            household_id,
            "nodes",
            &old_node_doc,
            rel,
            &[],
        )
        .await?;
    }
    let old_tenant_doc = create_as(
        &src,
        &node_did,
        "Tenant",
        &format!(
            r#"mutation {{ create_Tenant(input: {{ tenant_id: "default", node_did: "{}", display_name: "Default", default_tenant: true, created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    acp.add_relationship(
        &node_did,
        acp::Subject::entity_set("nodes", &old_node_doc, ""),
        household_id,
        "tenants",
        &old_tenant_doc,
        "parent",
        &[],
    )
    .await?;
    for rel in ["tenant_owner", "mailbox_recipient"] {
        acp.add_actor_relationship(
            &node_did,
            &fixture.owner,
            household_id,
            "tenants",
            &old_tenant_doc,
            rel,
            &[],
        )
        .await?;
    }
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
            r#"mutation {{ create_AgentSession(input: {{ session_id: "s3", node_did: "{}", requester_did: "{}", agent_did: "{}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            fixture.node.did(),
            fixture.owner,
            agent_did
        ),
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("agents", &old_agent_doc, ""),
        household_id,
        "sessions",
        &old_session_doc,
        "parent",
        &[],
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

    let req_resp = exec_vars(
        &src,
        &fixture.owner,
        "mutation($input: AgentRequestMutationInputArg!) { create_AgentRequest(input: $input) { _docID } }",
        json!({
            "input": {
                "request_id": "r3-1",
                "purpose": "normal",
                "node_did": fixture.node.did(),
                "requester_did": fixture.owner.as_str(),
                "agent_did": agent_did.as_str(),
                "session_id": "s3",
                "session_doc_id": old_session_doc,
                "agent_doc_id": old_agent_doc,
                "retry_key": "rk3-1",
                "content": "see image",
                "input": {
                    "attachments": [
                        { "name": "a.png", "mediaType": "image/png", "data": b64_a },
                        { "name": "a-dup.png", "mediaType": "image/png", "data": b64_a }
                    ],
                    "question_reply": { "mailbox_item_id": "mb-old", "answer": "yes" }
                },
                "lifecycle_state": "waitingForBackend",
                "created_at": "2026-01-01T00:00:01Z"
            }
        }),
    )
    .await?;
    let old_req = crate::graphql::created_doc_id(&req_resp, "AgentRequest")?;

    let source = OutputSource::Authored {
        key: "media-turn-1".to_owned(),
    };
    let writer = OutputWriter::RequestExecution {
        execution_generation: "gen-3".to_owned(),
    };
    let runs = vec![SegmentRun {
        stream: 0,
        bytes: u32::try_from(b64_a.len())?,
        declaration: Some(StreamDeclaration {
            block_index: 0,
            part_index: 0,
            payload: StreamPayload::Media {
                media_kind: MediaKind::Image,
            },
        }),
    }];
    let close = SourceClose::Closed {
        outcome: OutputOutcome::Complete,
        segments: 1,
        stream_bytes: vec![b64_a.len() as u64],
    };
    let seg_resp = exec_vars(
        &src,
        &agent_did,
        "mutation($input: AgentOutputSegmentMutationInputArg!) { create_AgentOutputSegment(input: $input) { _docID } }",
        json!({
            "input": {
                "node_did": fixture.node.did(),
                "requester_did": fixture.owner.as_str(),
                "session_id": "s3",
                "request_doc_id": old_req,
                "source_key": source.canonical_key(),
                "source": serde_json::to_value(&source)?,
                "writer": serde_json::to_value(&writer)?,
                "ordinal": 0,
                "runs": serde_json::to_value(&runs)?,
                "stream_bytes_after": [b64_a.len() as u64],
                "payload": b64_a,
                "close": serde_json::to_value(&close)?,
                "created_at": "2026-01-01T00:00:02Z"
            }
        }),
    )
    .await?;
    let old_seg = crate::graphql::created_doc_id(&seg_resp, "AgentOutputSegment")?;

    let rc8_media_block = MessageBlock::Media(MediaBlock {
        kind: MediaKind::Image,
        data: MediaData::Base64 {
            data: PayloadRef {
                close_doc_id: old_seg.clone(),
                stream: 0,
            },
        },
        media_type: None,
        detail: None,
        additional_params: None,
    });
    let doc_source_block = json!({
        "type": "document",
        "data": serde_json::to_value(DocumentSourceKind::Base64(b64_b.clone()))?
    });
    let _msg = exec_vars(
        &src,
        &agent_did,
        "mutation($input: AgentMessageMutationInputArg!) { create_AgentMessage(input: $input) { _docID } }",
        json!({
            "input": {
                "message_key": format!("authored:{old_req}:turn-1"),
                "session_id": "s3",
                "session_doc_id": old_session_doc,
                "agent_did": agent_did.as_str(),
                "creator_did": agent_did.as_str(),
                "node_did": fixture.node.did(),
                "requester_did": fixture.owner.as_str(),
                "request_doc_id": old_req,
                "sequence": 1,
                "role": "assistant",
                "blocks": [serde_json::to_value(&rc8_media_block)?, doc_source_block],
                "created_at": "2026-01-01T00:00:03Z"
            }
        }),
    )
    .await?;

    let _note = create_as(
        &src,
        &fixture.owner,
        "CustomPackNote",
        r#"mutation { create_CustomPackNote(input: { note_key: "pack-1", title: "Keep Me", body: "rc8 pack row" }) { _docID } }"#,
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
        execute_staged_migration(&fixture.data, &lock, InvocationMode::AutomaticOnStart, &ctx)
            .await?
            .expect("v3 migration report");
    assert_eq!(report.from_lineage, 3);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.extracted_attachments, 2);
    assert_eq!(report.custom_docs_migrated, 1);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let preflight = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock)
        .await?
        .check_compatibility(&fixture.key, None)
        .await?
        .preflight(&fixture.key, &fixture.node, DocumentAcp::Local)
        .await?;
    drop(preflight);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let target_household = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let nodes = exec_as(&promoted, &fixture.owner, "{ Node { _docID } }").await?;
    let new_node_id = gents_protocol::graphql::graphql_rows_from_response(&nodes, "Node")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let promoted_acp = promoted.document_acp();
    assert!(
        promoted_acp
            .check_named_permission(
                &node_did,
                "create_tenant",
                target_household,
                "nodes",
                &new_node_id
            )
            .await?
    );
    assert!(
        !promoted_acp
            .check_named_permission(&node_did, "update", target_household, "nodes", &new_node_id)
            .await?
    );
    let tenants = exec_as(&promoted, &fixture.owner, "{ Tenant { _docID _nodeID } }").await?;
    let tenant_rows = gents_protocol::graphql::graphql_rows_from_response(&tenants, "Tenant");
    assert_eq!(tenant_rows.len(), 1);
    assert_eq!(tenant_rows[0]["_nodeID"], new_node_id);
    let new_tenant_id = tenant_rows[0]["_docID"].as_str().unwrap();
    let tenant_rels = promoted_acp
        .list_relationships(&node_did, target_household, "tenants", new_tenant_id)
        .await?;
    assert!(!tenant_rels
        .iter()
        .any(|r| r.relation == "mailbox_recipient"));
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

    let reqs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentRequest { _docID _filed_underID lifecycle_state terminal_output terminalized_at input } }",
    )
    .await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&reqs, "AgentRequest");
    assert_eq!(req_rows.len(), 1);
    assert_eq!(req_rows[0]["lifecycle_state"], "interrupted");
    assert!(!req_rows[0]["terminalized_at"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    let term: TerminalOutput = serde_json::from_value(req_rows[0]["terminal_output"].clone())?;
    assert_eq!(term, TerminalOutput::NoMessage);
    assert!(req_rows[0]["input"].get("question_reply").is_none());
    let decoded_input: RequestInput = serde_json::from_value(req_rows[0]["input"].clone())?;
    assert_eq!(decoded_input.attachments.len(), 2);
    assert_eq!(decoded_input.attachments[0].digest, key_a.digest);

    let msgs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentMessage { blocks _filed_underID } }",
    )
    .await?;
    let msg_rows = gents_protocol::graphql::graphql_rows_from_response(&msgs, "AgentMessage");
    assert_eq!(msg_rows.len(), 1);
    assert!(!msg_rows[0]["_filed_underID"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    let decoded_media: MessageBlock = serde_json::from_value(msg_rows[0]["blocks"][0].clone())?;
    assert_eq!(
        decoded_media,
        MessageBlock::Media(MediaBlock {
            kind: MediaKind::Image,
            data: MediaData::Url { url: key_a.url() },
            media_type: None,
            detail: None,
            additional_params: None,
        })
    );
    let decoded_kind: DocumentSourceKind =
        serde_json::from_value(msg_rows[0]["blocks"][1]["data"].clone())?;
    assert_eq!(decoded_kind, DocumentSourceKind::Url(key_b.url()));

    let notes = exec_as(
        &promoted,
        &fixture.owner,
        "{ CustomPackNote { note_key title body } }",
    )
    .await?;
    let note_rows = gents_protocol::graphql::graphql_rows_from_response(&notes, "CustomPackNote");
    assert_eq!(note_rows.len(), 1);
    assert_eq!(note_rows[0]["note_key"], "pack-1");
    assert_eq!(note_rows[0]["body"], "rc8 pack row");

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
