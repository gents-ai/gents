use std::fs;

use gents_protocol::schemas::HomePolicyIds;

use super::super::*;
use super::{
    actor_context, create_as, create_fresh_1_0_home, exec_as, open_encrypted_node, TestResult,
};
use crate::local::backend_protection::{
    write_provenance_marker_for_lineage, LINEAGE_VERSION, PROVENANCE_MARKER,
};
use crate::local::document_acp::DocumentAcp;
use crate::local::store_compat;
use crate::node_scope::ContextCalls;
use crate::schema::catalog::{
    self, BaselineCollection, Catalog, OrdinaryIndex, OrdinaryIndexField,
};

#[nuclei::test]
async fn synthetic_boot_addition_registers_new_collection_and_index_in_place() -> TestResult {
    assert_eq!(
        change_rule(ChangeKind::NewCollection),
        ChangeRule {
            handling: ChangeHandling::InPlaceOnBoot,
            signer: MigrationSigner::Node,
            bumps_lineage: false,
        }
    );
    assert_eq!(
        change_rule(ChangeKind::NewOrdinaryIndex),
        ChangeRule {
            handling: ChangeHandling::InPlaceOnBoot,
            signer: MigrationSigner::Node,
            bumps_lineage: false,
        }
    );

    let fixture = create_fresh_1_0_home(21).await?;
    let node = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let _node_doc = create_as(
        &node,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Home One", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    node.shutdown().await?;
    drop(node);

    let ids = HomePolicyIds::node_store();
    const NEW_COLLECTION_NAME: &str = "SyntheticReleaseNote";
    const NEW_COLLECTION_SDL: &str = r#"type SyntheticReleaseNote @policy(id: "$household", resource: "configuration") {
    note_id: String @index(unique: true)
    tag: String
    body: String
}"#;
    let mut entries = catalog::baseline(ids).to_vec();
    entries.push(BaselineCollection {
        name: NEW_COLLECTION_NAME,
        sdl: NEW_COLLECTION_SDL,
        expected_version: None,
        expected_collection_id: None,
    });
    let mut indexes = catalog::ORDINARY_INDEXES.to_vec();
    const TAG_FIELDS: &[OrdinaryIndexField<'static>] = &[OrdinaryIndexField {
        name: "tag",
        descending: false,
    }];
    indexes.push(OrdinaryIndex {
        collection: NEW_COLLECTION_NAME,
        name: "idx_synthetic_release_note_tag",
        fields: TAG_FIELDS,
    });
    let extended_catalog = Catalog {
        baseline: &entries,
        ordinary_indexes: &indexes,
    };

    let reopened = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    catalog::ensure(&reopened, &extended_catalog).await?;

    let retained = exec_as(
        &reopened,
        &fixture.owner,
        "{ Node { node_did display_name } }",
    )
    .await?;
    let retained_rows = gents_protocol::graphql::graphql_rows_from_response(&retained, "Node");
    assert_eq!(retained_rows.len(), 1, "{retained}");
    assert_eq!(retained_rows[0]["display_name"], "Home One");

    let _note_doc = create_as(
        &reopened,
        &fixture.owner,
        "SyntheticReleaseNote",
        r#"mutation { create_SyntheticReleaseNote(input: { note_id: "n1", tag: "v1.1", body: "boot-added" }) { _docID note_id tag body } }"#,
    )
    .await?;
    let queried = exec_as(
        &reopened,
        &fixture.owner,
        r#"{ SyntheticReleaseNote(filter: { tag: { _eq: "v1.1" } }) { note_id body } }"#,
    )
    .await?;
    let note_rows =
        gents_protocol::graphql::graphql_rows_from_response(&queried, "SyntheticReleaseNote");
    assert_eq!(note_rows.len(), 1, "{queried}");
    assert_eq!(note_rows[0]["body"], "boot-added");

    let manifest = read_manifest(&fixture.data)?.expect("manifest retained");
    assert_eq!(manifest.lineage, LINEAGE_VERSION);
    assert_eq!(manifest.migrated_from, None);
    reopened.shutdown().await?;
    Ok(())
}

#[nuclei::test]
async fn synthetic_additive_nullable_schema_migration_preserves_docs_and_adds_field() -> TestResult
{
    let rule = change_rule(ChangeKind::AdditiveNullableField);
    assert_eq!(rule.handling, ChangeHandling::StagedMigration);
    assert_eq!(rule.signer, MigrationSigner::Node);
    assert!(rule.bumps_lineage);

    let fixture = create_fresh_1_0_home(31).await?;
    let node = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let _node_doc = create_as(
        &node,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Before Migration", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    node.shutdown().await?;
    drop(node);

    let target_lineage = LINEAGE_VERSION + 1;
    let ids = HomePolicyIds::node_store();
    begin_staged_migration(
        &fixture.data,
        LINEAGE_VERSION,
        target_lineage,
        ChangeKind::AdditiveNullableField,
    )?;

    let key = &fixture.key;
    let node_did = fixture.node.did().to_owned();
    let owner = fixture.owner.clone();
    run_staged_migration::<_, _, Box<dyn std::error::Error + Send + Sync>>(
        &fixture.data,
        |source, stage| {
            let node_did = node_did.clone();
            let owner = owner.clone();
            async move {
                copy_store_tree(&source, &stage)?;
                let staged = open_encrypted_node(&stage, key, &node_did).await?;
                let node_ctx = actor_context(&node_did);
                let patch = r#"[{"op":"add","path":"/Node/Fields/-","value":{"Name":"synthetic_v2_note","Kind":"String"}}]"#;
                staged.patch_collection_as(&node_ctx, patch).await?;
                let read = exec_as(
                    &staged,
                    &owner,
                    "{ Node { display_name synthetic_v2_note } }",
                )
                .await?;
                let rows = gents_protocol::graphql::graphql_rows_from_response(&read, "Node");
                assert_eq!(rows.len(), 1, "{read}");
                assert_eq!(rows[0]["display_name"], "Before Migration");
                assert!(rows[0]["synthetic_v2_note"].is_null());
                staged.shutdown().await?;
                drop(staged);

                fs::remove_file(stage.join(PROVENANCE_MARKER))?;
                let migrated_manifest = StoreManifest::for_migrated_store(
                    LINEAGE_VERSION,
                    target_lineage,
                    DocumentAcp::Local,
                    ManifestPolicyIds::from_home_policy_ids(ids),
                    format!("{}-v4-additive", store_compat::fingerprint(ids)),
                );
                write_manifest(&stage, &migrated_manifest)?;
                write_provenance_marker_for_lineage(
                    &stage,
                    key,
                    target_lineage,
                    storage::backends::DurabilityMode::Immediate,
                )
                .await?;
                Ok(())
            }
        },
    )
    .await?;

    assert_eq!(
        inspect_store_disposition(&fixture.data, target_lineage, false, false)?,
        OpenDisposition::Open
    );
    assert_eq!(
        inspect_store_disposition(&fixture.data, LINEAGE_VERSION, false, true)?,
        OpenDisposition::RefuseNewer
    );

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let read = exec_as(
        &promoted,
        &fixture.owner,
        "{ Node { display_name synthetic_v2_note } }",
    )
    .await?;
    let rows = gents_protocol::graphql::graphql_rows_from_response(&read, "Node");
    assert_eq!(rows.len(), 1, "{read}");
    assert_eq!(rows[0]["display_name"], "Before Migration");
    assert!(rows[0]["synthetic_v2_note"].is_null());

    let _new_doc = create_as(
        &promoted,
        &fixture.owner,
        "Node",
        r#"mutation { create_Node(input: { node_did: "did:key:z6Mkv4Peer", display_name: "After Migration", enabled: true, synthetic_v2_note: "migrated-ok" }) { _docID synthetic_v2_note } }"#,
    )
    .await?;
    let read_new = exec_as(
        &promoted,
        &fixture.owner,
        r#"{ Node(filter: { node_did: { _eq: "did:key:z6Mkv4Peer" } }) { synthetic_v2_note } }"#,
    )
    .await?;
    let new_rows = gents_protocol::graphql::graphql_rows_from_response(&read_new, "Node");
    assert_eq!(new_rows.len(), 1, "{read_new}");
    assert_eq!(new_rows[0]["synthetic_v2_note"], "migrated-ok");
    promoted.shutdown().await?;

    finish_staged_migration(&fixture.data, true)?;
    assert!(!retired_path(&fixture.data).exists());
    assert!(load_journal(&fixture.data)?.is_none());
    let final_manifest = read_manifest(&fixture.data)?.expect("migrated manifest");
    assert_eq!(final_manifest.lineage, target_lineage);
    assert_eq!(final_manifest.migrated_from, Some(LINEAGE_VERSION));
    Ok(())
}
