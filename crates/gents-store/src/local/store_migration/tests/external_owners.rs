use std::fs;
use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::super::journal::save_journal;
use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{create_actor_did, create_as, exec_as, open_encrypted_node, TestResult};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

#[nuclei::test]
async fn lineage_4_with_stale_prior_hop_journal_and_external_owners_migrates_verbatim() -> TestResult
{
    let fixture = create_legacy_pre_governed_home(83, 4).await?;
    let desktop_client = create_actor_did(&fixture.home, "desktop").await?;
    let deleted_agent = create_actor_did(&fixture.home, "deleted-agent").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = legacy_rc8_household_policy_id();
    let household_id = household_id.as_str();
    let nd = fixture.node.did();
    let ag = agent_did.as_str();

    let src = open_legacy_node(&fixture).await?;
    let owner_ctx =
        defra_core::RequestContext::default().with_identity(Some(fixture.owner.to_string()));
    for actor in [&desktop_client, &deleted_agent] {
        for perm in [
            acp::nac::NodePermission::CollectionGet,
            acp::nac::NodePermission::DocumentRead,
            acp::nac::NodePermission::DocumentUpdate,
        ] {
            src.add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), actor.as_str())
                .await?;
        }
    }

    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "Home", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let acp = src.document_acp();
    acp.add_actor_relationship(
        &fixture.owner,
        &desktop_client,
        household_id,
        "nodes",
        &old_node,
        "administrator",
        &[],
    )
    .await?;

    let old_agent = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{}", creation_nonce: "{}", node_did: "{nd}", display_name: "Eng", enabled: true }}) {{ _docID }} }}"#,
            agent_binding.agent_did, agent_binding.creation_nonce
        ),
    )
    .await?;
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

    let old_sess = create_as(
        &src,
        &desktop_client,
        "AgentSession",
        &format!(
            r#"mutation {{ create_AgentSession(input: {{ session_id: "desk-s1", node_did: "{nd}", requester_did: "{}", agent_did: "{ag}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#,
            desktop_client.as_str()
        ),
    )
    .await?;
    acp.add_relationship(
        &desktop_client,
        acp::Subject::entity_set("agents", &old_agent, ""),
        household_id,
        "sessions",
        &old_sess,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &desktop_client,
        &deleted_agent,
        household_id,
        "sessions",
        &old_sess,
        "working_agent",
        &[],
    )
    .await?;

    let _old_msg = create_as(
        &src,
        &deleted_agent,
        "AgentMessage",
        &format!(
            r#"mutation {{ create_AgentMessage(input: {{ message_key: "hist-1", session_id: "desk-s1", session_doc_id: "{old_sess}", agent_did: "{}", creator_did: "{}", node_did: "{nd}", requester_did: "{}", sequence: 1, role: "assistant", created_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#,
            deleted_agent.as_str(),
            deleted_agent.as_str(),
            desktop_client.as_str()
        ),
    )
    .await?;
    let _old_req = create_as(
        &src,
        &desktop_client,
        "AgentRequest",
        &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "desk-r1", purpose: "normal", node_did: "{nd}", requester_did: "{}", agent_did: "{ag}", session_id: "desk-s1", session_doc_id: "{old_sess}", agent_doc_id: "{old_agent}", retry_key: "rk-d1", content: "from desktop", lifecycle_state: "completed", created_at: "2026-01-01T00:00:02Z" }}) {{ _docID }} }}"#,
            desktop_client.as_str()
        ),
    )
    .await?;
    let custom_policy_yaml = r#"name: AtlasPackPolicy
resources:
  - name: claims
    relations:
      - name: reader
        types: [actor]
    permissions:
      - name: read
        expr: reader
      - name: update
      - name: delete
"#;
    let custom_policy_id = src
        .add_dac_policy_as(&owner_ctx, custom_policy_yaml)
        .await?;
    src.add_collection_as(
        &owner_ctx,
        &format!(
            r#"type AtlasClaim @policy(id: "{custom_policy_id}", resource: "claims") {{ claim_id: String body: String @crdt(type: text) }}"#
        ),
    )
    .await?;
    let _old_claim = create_as(
        &src,
        &desktop_client,
        "AtlasClaim",
        r#"mutation { create_AtlasClaim(input: { claim_id: "c-1", body: "pack-policy-preserved" }) { _docID } }"#,
    )
    .await?;
    let _old_note = create_as(
        &src,
        &desktop_client,
        "CustomPackNote",
        r#"mutation { create_CustomPackNote(input: { note_key: "desk-n1", title: "Desk", body: "owned-by-desktop" }) { _docID } }"#,
    )
    .await?;

    for perm in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
    ] {
        src.delete_nac_actor_relationship_as(&owner_ctx, perm.as_str(), deleted_agent.as_str())
            .await?;
    }
    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    fs::create_dir(retired_path(&fixture.data))?;
    fs::write(retired_path(&fixture.data).join("prior-hop"), b"v3-source")?;
    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: 2,
            to_lineage: 3,
            change_kind: ChangeKind::PolicyIdOrRuleChange,
            phase: MigrationPhase::Promoted,
            source_digest: None,
        },
        true,
    )?;
    let bad = inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, true);
    assert_eq!(bad.journal, JournalState::Corrupt);
    assert_eq!(bad.decision, StartupDecision::RefuseCorrupt);

    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: 3,
            to_lineage: 4,
            change_kind: ChangeKind::PolicyIdOrRuleChange,
            phase: MigrationPhase::Promoted,
            source_digest: None,
        },
        false,
    )?;
    let good = inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, true);
    assert_eq!(good.journal, JournalState::StalePromotedPriorHop);
    assert_eq!(good.decision, StartupDecision::RunExplicitStagedMigration);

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
            .expect("migration report");
    assert_eq!(report.from_lineage, 4);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let target_household_id = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let acp = promoted.document_acp();
    let sess = exec_as(&promoted, &fixture.owner, "{ AgentSession { _docID } }").await?;
    let new_sess = gents_protocol::graphql::graphql_rows_from_response(&sess, "AgentSession")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        acp.get_doc_owner(target_household_id, "sessions", &new_sess)
            .await?,
        Some(desktop_client.clone())
    );
    let msgs = exec_as(&promoted, &fixture.owner, "{ AgentMessage { _docID } }").await?;
    let new_msg = gents_protocol::graphql::graphql_rows_from_response(&msgs, "AgentMessage")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        acp.get_doc_owner(target_household_id, "children", &new_msg)
            .await?,
        Some(deleted_agent.clone())
    );
    let reqs = exec_as(&promoted, &fixture.owner, "{ AgentRequest { _docID } }").await?;
    let new_req = gents_protocol::graphql::graphql_rows_from_response(&reqs, "AgentRequest")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        acp.get_doc_owner(target_household_id, "delivered_requests", &new_req)
            .await?,
        Some(desktop_client.clone())
    );
    let notes = exec_as(&promoted, &fixture.owner, "{ CustomPackNote { _docID } }").await?;
    let new_note = gents_protocol::graphql::graphql_rows_from_response(&notes, "CustomPackNote")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        acp.get_doc_owner(target_household_id, "configuration", &new_note)
            .await?,
        Some(desktop_client.clone())
    );
    let claims = exec_as(&promoted, &fixture.owner, "{ AtlasClaim { _docID body } }").await?;
    let claim_rows = gents_protocol::graphql::graphql_rows_from_response(&claims, "AtlasClaim");
    assert_eq!(claim_rows.len(), 1);
    assert_eq!(claim_rows[0]["body"], "pack-policy-preserved");
    let new_claim = claim_rows[0]["_docID"].as_str().unwrap();
    assert_eq!(
        acp.get_doc_owner(&custom_policy_id, "claims", new_claim)
            .await?,
        Some(desktop_client)
    );
    assert!(
        !promoted
            .nac_manager()
            .check_permission(&deleted_agent, acp::nac::NodePermission::DocumentUpdate)
            .await?
    );
    drop(acp);
    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn prior_hop_reclaim_refuses_contradicting_migrated_from_missing_manifest_or_bad_hmac(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(86, 4).await?;
    fs::create_dir(retired_path(&fixture.data))?;
    let retired_marker = retired_path(&fixture.data).join("prior-hop");
    fs::write(&retired_marker, b"v3-source-bytes")?;

    let mut manifest = read_versioned_manifest(&fixture.data)?.expect("v4 manifest");
    manifest.migrated_from = Some(2);
    fs::write(
        manifest_path(&fixture.data),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: 3,
            to_lineage: 4,
            change_kind: ChangeKind::PolicyIdOrRuleChange,
            phase: MigrationPhase::Promoted,
            source_digest: None,
        },
        true,
    )?;
    let contradicting =
        inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, true);
    assert_eq!(contradicting.journal, JournalState::Corrupt);
    assert_eq!(contradicting.decision, StartupDecision::RefuseCorrupt);

    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    assert!(
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&retired_marker)?, b"v3-source-bytes");

    manifest.migrated_from = Some(3);
    fs::write(
        manifest_path(&fixture.data),
        serde_json::to_vec_pretty(&manifest)?,
    )?;
    let marker_file = fixture.data.join(".gents-private-backend-v4");
    let orig_marker = fs::read(&marker_file)?;
    fs::write(&marker_file, b"tampered-hmac")?;
    assert!(
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&retired_marker)?, b"v3-source-bytes");

    fs::write(&marker_file, orig_marker)?;
    let engine_manifest = fixture.data.join("MANIFEST");
    let saved_manifest = fs::read(&engine_manifest)?;
    fs::remove_file(&engine_manifest)?;
    let missing_engine =
        inspect_startup_admission(&fixture.data, InvocationMode::ExplicitMigrate, true);
    assert_eq!(missing_engine.journal, JournalState::Corrupt);
    assert!(
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await
            .is_err()
    );
    assert_eq!(fs::read(&retired_marker)?, b"v3-source-bytes");
    fs::write(&engine_manifest, saved_manifest)?;
    drop(lock);
    Ok(())
}
