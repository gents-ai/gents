use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use gents_protocol::file_changes::{StoredFileChanges, StoredFileImage};
use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use gents_protocol::transcript::TranscriptFactRef;

use super::super::*;
use super::legacy_fixtures::create_legacy_pre_governed_home;
use super::lineage4_seed::seed_pre_governed_lineage4;
use super::{create_actor_did, exec_as, grant_read_nac, open_encrypted_node, TestResult};
use crate::graphql::document_composite_version;
use crate::identity::{provision_agent_identity, resolve_agent_identity, verify_did_signature};
use crate::local::backend_protection::{ProtectedBackendStore, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

#[nuclei::test]
async fn real_pre_governed_lineage_4_home_migrates_all_collections_cids_signatures_and_pack_data(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(81, 4).await?;
    let authorized_admin = create_actor_did(&fixture.home, "admin").await?;
    let outsider = create_actor_did(&fixture.home, "outsider").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;

    let seeded = seed_pre_governed_lineage4(
        &fixture,
        &authorized_admin,
        &outsider,
        &agent_binding,
        &agent_did,
    )
    .await?;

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
    assert_eq!(report.custom_docs_migrated, 1);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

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

    let target_household = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let node_did = identity::Did::new(fixture.node.did())?;
    let nodes = exec_as(&promoted, &fixture.owner, "{ Node { _docID node_did } }").await?;
    let node_rows = gents_protocol::graphql::graphql_rows_from_response(&nodes, "Node");
    assert_eq!(node_rows.len(), 1);
    let new_node_id = node_rows[0]["_docID"].as_str().unwrap();
    let promoted_acp = promoted.document_acp();
    assert!(
        promoted_acp
            .check_named_permission(
                &node_did,
                "create_tenant",
                target_household,
                "nodes",
                new_node_id
            )
            .await?
    );
    assert!(
        !promoted_acp
            .check_named_permission(&node_did, "update", target_household, "nodes", new_node_id)
            .await?
    );
    let node_rels = promoted_acp
        .list_relationships(&fixture.owner, target_household, "nodes", new_node_id)
        .await?;
    assert!(node_rels
        .iter()
        .any(|r| r.relation == "tenant_creator" && r.subject == fixture.node.did()));
    assert!(!node_rels
        .iter()
        .any(|r| r.relation == "administrator" && r.subject == fixture.node.did()));

    let tenants = exec_as(
        &promoted,
        &fixture.owner,
        "{ Tenant { _docID tenant_id _nodeID } }",
    )
    .await?;
    let tenant_rows = gents_protocol::graphql::graphql_rows_from_response(&tenants, "Tenant");
    assert_eq!(tenant_rows.len(), 1);
    assert_eq!(tenant_rows[0]["_nodeID"], new_node_id);
    let new_tenant_id = tenant_rows[0]["_docID"].as_str().unwrap();
    let tenant_rels = promoted_acp
        .list_relationships(&node_did, target_household, "tenants", new_tenant_id)
        .await?;
    assert!(tenant_rels
        .iter()
        .any(|r| r.relation == "tenant_owner" && r.subject == fixture.owner.as_str()));
    assert!(!tenant_rels
        .iter()
        .any(|r| r.relation == "mailbox_recipient"));

    let agents = exec_as(&promoted, &fixture.owner, "{ Agent { _docID agent_did } }").await?;
    let agent_rows = gents_protocol::graphql::graphql_rows_from_response(&agents, "Agent");
    assert_eq!(agent_rows.len(), 1);
    let new_agent_id = agent_rows[0]["_docID"].as_str().unwrap().to_owned();
    assert_eq!(
        resolve_agent_identity(fixture.node.as_ref(), &agent_binding)?.did(),
        agent_binding.agent_did
    );

    let cursors = exec_as(
        &promoted,
        &fixture.owner,
        "{ ExternalImportCursor { _docID _agentID } }",
    )
    .await?;
    let cursor_rows =
        gents_protocol::graphql::graphql_rows_from_response(&cursors, "ExternalImportCursor");
    assert_eq!(cursor_rows.len(), 1);
    assert_eq!(cursor_rows[0]["_agentID"], new_agent_id);
    let new_cursor_id = cursor_rows[0]["_docID"].as_str().unwrap();
    let cursor_rels = promoted_acp
        .list_relationships(
            &agent_did,
            target_household,
            "agent_children",
            new_cursor_id,
        )
        .await?;
    assert!(!cursor_rels.iter().any(|r| r.relation == "working_agent"));

    let reqs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentRequest { _docID request_id lifecycle_state superseded_by_request_doc_id terminal_output execution_generation } }",
    )
    .await?;
    let req_rows = gents_protocol::graphql::graphql_rows_from_response(&reqs, "AgentRequest");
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
    assert_eq!(r1["superseded_by_request_doc_id"], r2_id);
    assert_eq!(r2["lifecycle_state"], "pending");
    assert!(r2["execution_generation"].is_null());

    let budgets = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentRequestRetryBudget { _requestID request_doc_id max_retries signature } }",
    )
    .await?;
    let b_rows =
        gents_protocol::graphql::graphql_rows_from_response(&budgets, "AgentRequestRetryBudget");
    assert_eq!(b_rows.len(), 1);
    assert_eq!(b_rows[0]["request_doc_id"], r1_id);
    let new_sig = STANDARD.decode(b_rows[0]["signature"].as_str().unwrap())?;
    let expected_payload = format!(
        "gents/request-retry-budget/v1\n{}\n{r1_id}\n3",
        fixture.node.did()
    );
    assert!(verify_did_signature(
        fixture.node.did(),
        expected_payload.as_bytes(),
        &new_sig
    )?);

    let msgs = exec_as(
        &promoted,
        &fixture.owner,
        "{ AgentMessage { _docID message_key _version { cid height fieldName } } }",
    )
    .await?;
    let msg_rows = gents_protocol::graphql::graphql_rows_from_response(&msgs, "AgentMessage");
    let new_msg_id = msg_rows[0]["_docID"].as_str().unwrap();
    let new_msg_cid = document_composite_version(&msg_rows[0], "AgentMessage")?
        .unwrap()
        .cid;
    assert_eq!(
        msg_rows[0]["message_key"],
        format!("authored:{r1_id}:turn-1")
    );

    let comps = exec_as(
        &promoted,
        &fixture.owner,
        "{ CompactionEntry { _filed_underID source_message_versions } }",
    )
    .await?;
    let comp_rows = gents_protocol::graphql::graphql_rows_from_response(&comps, "CompactionEntry");
    let remapped_refs: Vec<TranscriptFactRef> =
        serde_json::from_value(comp_rows[0]["source_message_versions"].clone())?;
    assert_eq!(remapped_refs[0].doc_id, new_msg_id);
    assert_eq!(remapped_refs[0].commit_cid, new_msg_cid);

    let rendered = exec_as(
        &promoted,
        &fixture.owner,
        "{ RenderedRequest { _filed_underID request_doc_id request_json } }",
    )
    .await?;
    let rr_rows = gents_protocol::graphql::graphql_rows_from_response(&rendered, "RenderedRequest");
    assert_eq!(rr_rows.len(), 1);
    assert_eq!(rr_rows[0]["request_doc_id"], r1_id);
    let parsed_rr: serde_json::Value =
        serde_json::from_str(rr_rows[0]["request_json"].as_str().unwrap())?;
    assert_ne!(parsed_rr["blocks"][0]["doc_id"], seeded.old_blk);
    assert_ne!(
        parsed_rr["blocks"][0]["field_commit_cid"],
        seeded.old_blk_payload_cid
    );

    let tfcs = exec_as(&promoted, &agent_did, "{ ToolFileChange { file_changes } }").await?;
    let tfc_rows = gents_protocol::graphql::graphql_rows_from_response(&tfcs, "ToolFileChange");
    let new_changes: StoredFileChanges =
        serde_json::from_value(tfc_rows[0]["file_changes"].clone())?;
    if let (StoredFileImage::File { version: v1, .. }, StoredFileImage::File { version: v2, .. }) = (
        &new_changes.changes[0].before,
        &new_changes.changes[0].after,
    ) {
        let r_v1 = exec_as(
            &promoted,
            &agent_did,
            &format!(r#"{{ ToolFileContent(cid: ["{v1}"]) {{ text }} }}"#),
        )
        .await?;
        let r_v2 = exec_as(
            &promoted,
            &agent_did,
            &format!(r#"{{ ToolFileContent(cid: ["{v2}"]) {{ text }} }}"#),
        )
        .await?;
        assert_eq!(
            gents_protocol::graphql::graphql_rows_from_response(&r_v1, "ToolFileContent")[0]
                ["text"],
            "v1-text"
        );
        assert_eq!(
            gents_protocol::graphql::graphql_rows_from_response(&r_v2, "ToolFileContent")[0]
                ["text"],
            "v2-text"
        );
    } else {
        panic!("expected File images in migrated ToolFileChange");
    }

    let owed = exec_as(
        &promoted,
        &fixture.owner,
        "{ OwedDelivery { _nodeID subject_doc_id } }",
    )
    .await?;
    let owed_rows = gents_protocol::graphql::graphql_rows_from_response(&owed, "OwedDelivery");
    assert_eq!(owed_rows.len(), 1);
    assert_eq!(owed_rows[0]["subject_doc_id"], r1_id);

    let ev_cursors = exec_as(&promoted, &fixture.owner, "{ EventSourceCursor { after } }").await?;
    let ev_rows =
        gents_protocol::graphql::graphql_rows_from_response(&ev_cursors, "EventSourceCursor");
    assert_eq!(ev_rows.len(), 1);
    assert_ne!(ev_rows[0]["after"], "999999");

    let notes = exec_as(
        &promoted,
        &fixture.owner,
        "{ CustomPackNote { note_key body } }",
    )
    .await?;
    let note_rows = gents_protocol::graphql::graphql_rows_from_response(&notes, "CustomPackNote");
    assert_eq!(note_rows.len(), 1);
    assert_eq!(note_rows[0]["body"], "preserve");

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
