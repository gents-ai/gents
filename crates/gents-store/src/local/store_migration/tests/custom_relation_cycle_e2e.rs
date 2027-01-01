use std::sync::Arc;

use defra_core::RequestContext;
use serde_json::json;

use super::super::export::export_source_snapshot;
use super::super::*;
use super::legacy_fixtures::{create_legacy_pre_governed_home, open_legacy_node};
use super::{create_as, exec_as, open_encrypted_node, TestResult};
use crate::local::home;
use crate::node_scope::ContextCalls as _;

#[nuclei::test]
async fn custom_collection_set_cycle_self_ref_and_fail_fast_export() -> TestResult {
    let fixture = create_legacy_pre_governed_home(92, 4).await?;
    let owner_ctx = RequestContext::default().with_identity(Some(fixture.owner.to_string()));
    let src = open_legacy_node(&fixture).await?;

    let _old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Cycles", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;

    let cycle_sdl = r#"
type CycleA {
  label: String!
  peer_b: CycleB @relation(name: "ab_edge")
}
type CycleB {
  label: String!
  peer_a: CycleA @relation(name: "ba_edge")
}
type TreeNode {
  name: String!
  parent: TreeNode
  children: [TreeNode]
}
"#;
    src.add_collection_as(&owner_ctx, cycle_sdl).await?;

    let old_a = create_as(
        &src,
        &fixture.owner,
        "CycleA",
        r#"mutation { create_CycleA(input: { label: "A1" }) { _docID } }"#,
    )
    .await?;
    let old_b = create_as(
        &src,
        &fixture.owner,
        "CycleB",
        &format!(
            r#"mutation {{ create_CycleB(input: {{ label: "B1", _peer_aID: "{old_a}" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    exec_as(
        &src,
        &fixture.owner,
        &format!(
            r#"mutation {{ update_CycleA(docID: ["{old_a}"], input: {{ _peer_bID: "{old_b}" }}) {{ _docID }} }}"#
        ),
    )
    .await?;

    let old_root = create_as(
        &src,
        &fixture.owner,
        "TreeNode",
        r#"mutation { create_TreeNode(input: { name: "root" }) { _docID } }"#,
    )
    .await?;
    let _old_child = create_as(
        &src,
        &fixture.owner,
        "TreeNode",
        &format!(
            r#"mutation {{ create_TreeNode(input: {{ name: "child", _parentID: "{old_root}" }}) {{ _docID }} }}"#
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
    assert_eq!(report.custom_docs_migrated, 4);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let cycle_a = exec_as(
        &promoted,
        &fixture.owner,
        "{ CycleA { label peer_b { label peer_a { label } } } }",
    )
    .await?;
    let a_rows = gents_protocol::graphql::graphql_rows_from_response(&cycle_a, "CycleA");
    assert_eq!(a_rows.len(), 1);
    assert_eq!(a_rows[0]["peer_b"]["label"], json!("B1"));
    assert_eq!(a_rows[0]["peer_b"]["peer_a"]["label"], json!("A1"));

    let tree = exec_as(
        &promoted,
        &fixture.owner,
        "{ TreeNode { name parent { name } children { name } } }",
    )
    .await?;
    let tree_rows = gents_protocol::graphql::graphql_rows_from_response(&tree, "TreeNode");
    assert_eq!(tree_rows.len(), 2);
    let root = tree_rows
        .iter()
        .find(|r| r["name"] == json!("root"))
        .expect("root node");
    assert_eq!(root["children"][0]["name"], json!("child"));
    let child = tree_rows
        .iter()
        .find(|r| r["name"] == json!("child"))
        .expect("child node");
    assert_eq!(child["parent"]["name"], json!("root"));

    promoted.shutdown().await?;
    drop(lock);

    let fail_fixture = create_legacy_pre_governed_home(93, 4).await?;
    let fail_ctx = RequestContext::default().with_identity(Some(fail_fixture.owner.to_string()));
    let fail_src = open_legacy_node(&fail_fixture).await?;
    fail_src
        .add_collection_as(&fail_ctx, "interface EmbeddedOnly { tag: String }")
        .await?;
    fail_src.shutdown().await?;
    drop(fail_src);
    home::wait_for_engine_release(&fail_fixture.data).await?;

    let err = export_source_snapshot(
        &fail_fixture.data,
        Arc::new(fail_fixture.key.clone_for_test()),
        fail_fixture.node.did(),
    )
    .await
    .err()
    .expect("unsupported custom schema must fail fast during export");
    assert!(matches!(err, StoreMigrationError::CustomCollection { .. }));
    Ok(())
}
