use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::super::*;
use super::legacy_fixtures::{create_legacy_pre_governed_home, open_legacy_node};
use super::{create_as, exec_as, open_encrypted_node, TestResult};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::ProtectedBackendStore;
use crate::local::document_acp::DocumentAcp;
use crate::local::home;

#[nuclei::test]
async fn paginated_chunk_export_and_spill_store_round_trips_large_payloads_cleanly() -> TestResult {
    let fixture = create_legacy_pre_governed_home(84, 4).await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let nd = fixture.node.did();
    let ag = agent_did.as_str();
    let ow = fixture.owner.as_str();

    let src = open_legacy_node(&fixture).await?;
    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "Spill", enabled: true }}) {{ _docID }} }}"#
        ),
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
    let acp = src.document_acp();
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
        &fixture.owner,
        "AgentSession",
        &format!(
            r#"mutation {{ create_AgentSession(input: {{ session_id: "spill-s1", node_did: "{nd}", requester_did: "{ow}", agent_did: "{ag}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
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
    let payload_body = "X".repeat(8192);
    for seq in 0..140u32 {
        let _ = create_as(
            &src,
            &fixture.owner,
            "RenderedRequestBlock",
            &format!(
                r#"mutation {{ create_RenderedRequestBlock(input: {{ session_doc_id: "{old_sess}", agent_did: "{ag}", content_key: "blk-{seq:03}", payload: "{payload_body}-{seq:03}", byte_len: 8196, created_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#
            ),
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
    let report =
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await?
            .expect("migration report");
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);
    assert!(!spill_file_path(&fixture.data).exists());
    assert!(!export_scratch_path(&fixture.data).exists());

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
    let blks = exec_as(
        &promoted,
        &fixture.owner,
        "{ RenderedRequestBlock { content_key payload } }",
    )
    .await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&blks, "RenderedRequestBlock");
    assert_eq!(rows.len(), 140);
    assert!(rows.iter().any(|r| {
        r["content_key"] == "blk-139" && r["payload"] == format!("{payload_body}-139")
    }));
    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}

#[test]
fn encrypted_spill_store_protects_plaintext_permissions_aad_and_refuses_symlinks() -> TestResult {
    use super::super::export::{SpillHandle, SpillWriter};
    use crate::local::store_key::StoreKey;
    use serde_json::{Map, Value};

    let tmp = tempfile::tempdir()?;
    let data = tmp.path().join("data");
    let spill_dir = spill_file_path(&data);
    let key = StoreKey::generate_for_test();

    let mut writer = SpillWriter::create(spill_dir.clone(), &key)?;
    let mut fields = Map::new();
    fields.insert(
        "secret_token".to_owned(),
        Value::String("PACK_SECRET_DO_NOT_LEAK_98765".to_owned()),
    );
    let handle = writer.append_fields(7, &fields)?;
    let store = writer.finish()?;

    let raw_bytes = std::fs::read(store.path())?;
    assert!(
        !raw_bytes
            .windows(b"PACK_SECRET_DO_NOT_LEAK_98765".len())
            .any(|w| w == b"PACK_SECRET_DO_NOT_LEAK_98765"),
        "plaintext secret must never appear in spill file on disk"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&spill_dir)?.permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(store.path())?.permissions().mode() & 0o777,
            0o600
        );
    }

    assert_eq!(store.read_fields(handle)?, fields);
    let wrong_col = SpillHandle {
        collection_index: handle.collection_index + 1,
        ..handle
    };
    assert!(store.read_fields(wrong_col).is_err());
    drop(store);
    assert!(!spill_dir.exists());

    #[cfg(unix)]
    {
        let victim = tmp.path().join("victim.txt");
        std::fs::write(&victim, b"preserve-me")?;
        std::os::unix::fs::symlink(&victim, &spill_dir)?;
        let err = SpillWriter::create(spill_dir.clone(), &key)
            .err()
            .expect("symlink spill path must be refused");
        assert!(matches!(err, StoreMigrationError::SymlinkPath { .. }));
        assert_eq!(std::fs::read(&victim)?, b"preserve-me");
    }
    Ok(())
}
