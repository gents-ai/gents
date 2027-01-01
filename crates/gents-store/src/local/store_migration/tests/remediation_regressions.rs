use std::collections::BTreeMap;
use std::fs;
use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use schema::{FieldKind, IndexDescription, IndexKind, ScalarArrayKind, VectorIndexDescription};
use serde_json::json;

use super::super::export::{collection_version_to_sdl, policy_to_yaml, SchemaLookup};
use super::super::fs_ops::sync_tree;
use super::super::journal::save_journal;
use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{create_as, exec_as, open_encrypted_node, TestResult};
use crate::local::backend_protection::{ProtectedBackendStore, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

#[nuclei::test]
async fn staging_resume_rebinds_stale_3_to_4_journal_to_current_lineage() -> TestResult {
    let fixture = create_legacy_pre_governed_home(85, 3).await?;
    let src = open_legacy_node(&fixture).await?;
    let _old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Drift", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;

    fs::create_dir(staging_path(&fixture.data))?;
    fs::write(staging_path(&fixture.data).join("abandoned"), b"v4-partial")?;
    save_journal(
        &fixture.data,
        &StagedMigrationJournal {
            version: MIGRATION_JOURNAL_VERSION,
            from_lineage: 3,
            to_lineage: 4,
            change_kind: ChangeKind::BreakingSchemaChange,
            phase: MigrationPhase::Staging,
            source_digest: None,
        },
        true,
    )?;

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
    assert_eq!(report.from_lineage, 3);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);

    let journal = load_journal(&fixture.data)?.expect("promoted journal");
    assert_eq!(journal.phase, MigrationPhase::Promoted);
    assert_eq!(journal.from_lineage, 3);
    assert_eq!(journal.to_lineage, LINEAGE_VERSION);

    let manifest = read_manifest(&fixture.data)?.expect("manifest");
    assert_eq!(manifest.lineage, LINEAGE_VERSION);
    assert_eq!(manifest.migrated_from, Some(3));

    let preflight = ProtectedBackendStore::open(&fixture.data, &fixture.key, &lock)
        .await?
        .check_compatibility(&fixture.key, None)
        .await?
        .preflight(&fixture.key, &fixture.node, DocumentAcp::Local)
        .await?;
    drop(preflight);
    assert!(!retired_path(&fixture.data).exists());
    assert!(load_journal(&fixture.data)?.is_none());
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn custom_pack_schema_round_trips_scalar_arrays_desc_index_default_retention_and_policy_remap(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(87, 4).await?;
    let owner_ctx =
        defra_core::RequestContext::default().with_identity(Some(fixture.owner.to_string()));
    let nd = fixture.node.did();
    let src = open_legacy_node(&fixture).await?;

    let _old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "Pack", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;

    let pack_policy = r#"name: RichPackPolicy
resources:
  - name: items
    relations:
      - name: viewer
        types: [actor]
    permissions:
      - name: read
        expr: viewer
      - name: update
      - name: delete
"#;
    let custom_policy_id = src.add_dac_policy_as(&owner_ctx, pack_policy).await?;

    let custom_sdl = format!(
        r#"type RichPackRecord @policy(id: "{custom_policy_id}", resource: "items") @retention(maxDepth: 5) @index(name: "idx_created_desc", fields: [{{field: "created_at", direction: DESC}}]) {{
    scores: [Int!]
    weights: [Float64]
    flags: [Boolean!]
    status: String @default(value: "active")
    created_at: String
    body: String @fulltext(language: "english", k1: 1.5, b: 0.8)
}}"#
    );
    src.add_collection_as(&owner_ctx, &custom_sdl).await?;
    let _rec = create_as(
        &src,
        &fixture.owner,
        "RichPackRecord",
        r#"mutation { create_RichPackRecord(input: { scores: [1, 2, 3], weights: [1.5, null, 2.25], flags: [true, false], created_at: "2026-01-01T00:00:00Z", body: "fulltext search body" }) { _docID } }"#,
    )
    .await?;

    let household_id = legacy_rc8_household_policy_id();
    let household_id = household_id.as_str();
    let binding_sdl = gents_protocol::schemas::PROJECTION_ACP_BINDING
        .replace(BuiltInPolicy::Household.placeholder(), household_id);
    src.add_collection_as(&owner_ctx, &binding_sdl).await?;
    let _binding = create_as(
        &src,
        &fixture.owner,
        "ProjectionAcpBinding",
        &format!(
            r#"mutation {{ create_ProjectionAcpBinding(input: {{ binding_id: "b1", node_did: "{nd}", agent_did: "did:key:z6MkProj", projection_id: "p1", policy_id: "{custom_policy_id}", staged_policy_id: "{custom_policy_id}", previous_policy_id: "{custom_policy_id}", publication_status: "published", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;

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

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let cols = promoted
        .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
        .await?;
    let rich = cols
        .iter()
        .find(|c| c.is_active && c.name == "RichPackRecord")
        .expect("RichPackRecord registered");
    assert_eq!(rich.retention_max_depth, Some(5));
    let field = |name: &str| rich.fields.iter().find(|f| f.name == name).unwrap();
    assert_eq!(
        field("scores").kind,
        FieldKind::ScalarArray(ScalarArrayKind::IntArray)
    );
    assert_eq!(
        field("weights").kind,
        FieldKind::ScalarArray(ScalarArrayKind::NillableFloat64Array)
    );
    assert_eq!(
        field("flags").kind,
        FieldKind::ScalarArray(ScalarArrayKind::BoolArray)
    );
    assert_eq!(field("status").default_value, Some(json!("active")));
    assert!(rich.indexes.iter().any(|idx| {
        idx.fields.len() == 1 && idx.fields[0].name == "created_at" && idx.fields[0].descending
    }));
    assert!(rich
        .fulltext_indexes
        .iter()
        .any(|ft| ft.field_name == "body" && ft.language == "english"));

    let rows_resp = exec_as(
        &promoted,
        &fixture.owner,
        "{ RichPackRecord { scores weights flags status body } }",
    )
    .await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&rows_resp, "RichPackRecord");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["scores"], json!([1, 2, 3]));
    assert_eq!(rows[0]["flags"], json!([true, false]));
    assert_eq!(rows[0]["status"], json!("active"));

    let binding_resp = exec_as(
        &promoted,
        &fixture.owner,
        "{ ProjectionAcpBinding { policy_id enabled } }",
    )
    .await?;
    let bindings =
        gents_protocol::graphql::graphql_rows_from_response(&binding_resp, "ProjectionAcpBinding");
    assert_eq!(bindings.len(), 1);
    let migrated_policy_id = bindings[0]["policy_id"].as_str().unwrap();
    assert_eq!(migrated_policy_id, custom_policy_id);
    assert!(promoted
        .get_dac_policy_as(&owner_ctx, migrated_policy_id)
        .await?
        .is_some());

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn local_agent_missing_agent_did_fails_closed() -> TestResult {
    let fixture = create_legacy_pre_governed_home(88, 4).await?;
    let src = open_legacy_node(&fixture).await?;
    let _bad = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ node_did: "{}", display_name: "NoDid", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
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
        .expect_err("local agent missing agent_did must fail closed");
    assert!(matches!(
        err,
        StoreMigrationError::OwnerCustodyRefused {
            verdict: CustodyVerdict::RefuseAgentDerivationMismatch,
            ..
        }
    ));
    drop(lock);
    Ok(())
}

#[test]
fn unsupported_custom_schema_policy_restrictions_and_symlinks_fail_closed() -> TestResult {
    let ids = HomePolicyIds::node_store();
    let empty = BTreeMap::new();
    let household = ids.id(BuiltInPolicy::Household).to_owned();

    let mut embedded = schema::CollectionVersion::new("EmbeddedChild", "v1", "c1", vec![]);
    embedded.is_embedded_only = true;
    let embedded_lookup = SchemaLookup::from_versions([&embedded]);
    assert!(matches!(
        collection_version_to_sdl(&embedded, &empty, ids, &empty, &embedded_lookup),
        Err(StoreMigrationError::CustomCollection { .. })
    ));

    let mut vec_col = schema::CollectionVersion::new("VecCol", "v1", "c1", vec![]);
    vec_col.indexes.push(IndexDescription {
        name: "idx_vec".to_owned(),
        id: 1,
        fields: vec![schema::IndexedFieldDescription {
            name: "v".to_owned(),
            descending: false,
        }],
        unique: false,
        kind: Some(IndexKind::Vector(VectorIndexDescription::default())),
        auto_generated: false,
    });
    let vec_lookup = SchemaLookup::from_versions([&vec_col]);
    assert!(matches!(
        collection_version_to_sdl(&vec_col, &empty, ids, &empty, &vec_lookup),
        Err(StoreMigrationError::CustomCollection { .. })
    ));

    let mut pol = acp::Policy::new(&household, "BadRestriction");
    let mut rel = acp::Relation::direct("reader");
    rel.subject_restriction = Some(acp::SubjectRestriction::TypedWildcard {
        resource: "nodes".to_owned(),
    });
    let mut res = acp::Resource::new("docs");
    res.relations.push(rel);
    pol.resources.push(res);
    assert!(matches!(
        policy_to_yaml(&pol),
        Err(StoreMigrationError::CustomCollection { .. })
    ));

    #[cfg(unix)]
    {
        let tmp = tempfile::tempdir()?;
        let target = tmp.path().join("real");
        fs::write(&target, b"ok")?;
        std::os::unix::fs::symlink(&target, tmp.path().join("link"))?;
        assert!(matches!(
            sync_tree(tmp.path()),
            Err(StoreMigrationError::SymlinkPath { .. })
        ));
    }
    Ok(())
}
