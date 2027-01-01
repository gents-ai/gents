use std::sync::Arc;

use defra_core::RequestContext;
use schema::{CType, DistanceMetric, IndexKind, VectorAlgorithm};
use serde_json::json;

use super::super::*;
use super::legacy_fixtures::{create_legacy_pre_governed_home, open_legacy_node};
use super::{
    create_actor_did, create_as, exec_as, grant_read_nac, open_encrypted_node, TestResult,
};
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

const AMY_POLICY_YAML: &str = r#"name: AmyProjectHistory
resources:
  - name: history
    relations:
      - name: writer
        types: [actor]
      - name: reader
        types: [actor]
    permissions:
      - name: read
        expr: reader + writer
      - name: update
        expr: writer
      - name: delete
        expr: writer
"#;

fn amy_project_history_sdl(policy_id: &str) -> String {
    format!(
        r#"type ProjectHistory @policy(id: "{policy_id}", resource: "history") {{
  project_key: String! @immutable @index(unique: true)
  title: String! @immutable
  body: String! @crdt(type: text) @fulltext(language: "english")
  basis: String! @index
  reviewed_at: String!
  embedding: [Float32!] @index(vector: {{dimensions: 256, diskann: {{R: 64, lBuild: 100, lSearch: 100}}}})
  embed_model_id: String
  sources: [HistorySource]
}}

type HistorySource @policy(id: "{policy_id}", resource: "history") {{
  link_key: String! @immutable @index(unique: true)
  project: ProjectHistory
  source_key: String! @immutable @index
  source_version: String! @immutable
  source_kind: String! @immutable
  source_label: String! @immutable
  locator: String! @immutable
}}"#
    )
}

fn embedding_256(seed: f32) -> Vec<f32> {
    (0..256).map(|i| seed + (i as f32) * 0.001).collect()
}

fn embedding_literal(values: &[f32]) -> String {
    let inner = values
        .iter()
        .map(|v| format!("{v:.6}"))
        .collect::<Vec<_>>()
        .join(", ");
    format!("[{inner}]")
}

#[nuclei::test]
async fn amy_project_history_relations_vector_fulltext_and_acp_round_trip() -> TestResult {
    let fixture = create_legacy_pre_governed_home(91, 3).await?;
    let owner_ctx = RequestContext::default().with_identity(Some(fixture.owner.to_string()));
    let reader = create_actor_did(&fixture.home, "amy-reader").await?;
    let src = open_legacy_node(&fixture).await?;

    let _old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Studio1", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;

    let amy_policy_id = src.add_dac_policy_as(&owner_ctx, AMY_POLICY_YAML).await?;
    src.add_collection_as(&owner_ctx, &amy_project_history_sdl(&amy_policy_id))
        .await?;

    let emb_alpha = embedding_256(0.1);
    let emb_beta = embedding_256(0.5);
    let old_proj_alpha = create_as(
        &src,
        &fixture.owner,
        "ProjectHistory",
        &format!(
            r#"mutation {{ create_ProjectHistory(input: {{
                project_key: "proj-alpha",
                title: "Alpha Architecture",
                body: "Vector DiskANN and bidirectional relations migrated cleanly",
                basis: "review",
                reviewed_at: "2026-12-30T00:00:00Z",
                embedding: {},
                embed_model_id: "bge-small"
            }}) {{ _docID }} }}"#,
            embedding_literal(&emb_alpha)
        ),
    )
    .await?;
    exec_as(
        &src,
        &fixture.owner,
        &format!(
            r#"mutation {{ update_ProjectHistory(docID: ["{old_proj_alpha}"], input: {{ reviewed_at: "2026-12-30T02:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let old_proj_beta = create_as(
        &src,
        &fixture.owner,
        "ProjectHistory",
        &format!(
            r#"mutation {{ create_ProjectHistory(input: {{
                project_key: "proj-beta",
                title: "Beta Notes",
                body: "Secondary project history body",
                basis: "draft",
                reviewed_at: "2026-12-30T01:00:00Z",
                embedding: {},
                embed_model_id: "bge-small"
            }}) {{ _docID }} }}"#,
            embedding_literal(&emb_beta)
        ),
    )
    .await?;

    let old_src_1 = create_as(
        &src,
        &fixture.owner,
        "HistorySource",
        &format!(
            r#"mutation {{ create_HistorySource(input: {{
                link_key: "link-1",
                _projectID: "{old_proj_alpha}",
                source_key: "src-git-1",
                source_version: "v1",
                source_kind: "commit",
                source_label: "Initial schema",
                locator: "git://repo/1"
            }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let _old_src_2 = create_as(
        &src,
        &fixture.owner,
        "HistorySource",
        &format!(
            r#"mutation {{ create_HistorySource(input: {{
                link_key: "link-2",
                _projectID: "{old_proj_alpha}",
                source_key: "src-doc-2",
                source_version: "v2",
                source_kind: "doc",
                source_label: "Design spec",
                locator: "doc://spec/2"
            }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let _old_src_3 = create_as(
        &src,
        &fixture.owner,
        "HistorySource",
        &format!(
            r#"mutation {{ create_HistorySource(input: {{
                link_key: "link-3",
                _projectID: "{old_proj_beta}",
                source_key: "src-doc-3",
                source_version: "v1",
                source_kind: "note",
                source_label: "Beta note",
                locator: "doc://beta/3"
            }}) {{ _docID }} }}"#
        ),
    )
    .await?;

    src.document_acp()
        .add_relationship(
            &fixture.owner,
            acp::Subject::entity(reader.clone()),
            &amy_policy_id,
            "history",
            &old_proj_alpha,
            "reader",
            &[],
        )
        .await?;
    src.document_acp()
        .add_relationship(
            &fixture.owner,
            acp::Subject::entity(reader.clone()),
            &amy_policy_id,
            "history",
            &old_src_1,
            "reader",
            &[],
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
    assert_eq!(report.from_lineage, 3);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);
    assert_eq!(report.custom_docs_migrated, 5);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let cols = promoted
        .get_collections_as(&owner_ctx, &schema::CollectionSelector::all())
        .await?;
    let proj_cv = cols
        .iter()
        .find(|c| c.is_active && c.name == "ProjectHistory")
        .expect("ProjectHistory registered");
    let src_cv = cols
        .iter()
        .find(|c| c.is_active && c.name == "HistorySource")
        .expect("HistorySource registered");

    assert_eq!(
        proj_cv.policy.as_ref().map(|p| p.resource_name.as_str()),
        Some("history")
    );
    assert_eq!(
        src_cv.policy.as_ref().map(|p| p.resource_name.as_str()),
        Some("history")
    );
    assert!(proj_cv
        .fulltext_indexes
        .iter()
        .any(|ft| ft.field_name == "body" && ft.language == "english"));
    assert_eq!(
        proj_cv.field_by_name("body").map(|f| f.crdt_type),
        Some(CType::Text)
    );
    let vec_idx = proj_cv
        .indexes
        .iter()
        .find_map(|idx| match &idx.kind {
            Some(IndexKind::Vector(v))
                if idx.fields.first().map(|f| f.name.as_str()) == Some("embedding") =>
            {
                Some(*v)
            }
            _ => None,
        })
        .expect("DiskANN vector index on embedding");
    assert_eq!(vec_idx.algorithm, VectorAlgorithm::DiskAnn);
    assert_eq!(vec_idx.metric, DistanceMetric::Cosine);
    assert_eq!(vec_idx.dimensions, 256);
    let diskann = vec_idx.diskann.expect("diskann params");
    assert_eq!(
        (diskann.r, diskann.l_build, diskann.l_search),
        (64, 100, 100)
    );

    let proj_resp = exec_as(
        &promoted,
        &fixture.owner,
        "{ ProjectHistory { _docID project_key title body embedding sources { link_key source_key } } }",
    )
    .await?;
    let proj_rows =
        gents_protocol::graphql::graphql_rows_from_response(&proj_resp, "ProjectHistory");
    assert_eq!(proj_rows.len(), 2);
    let alpha_row = proj_rows
        .iter()
        .find(|r| r["project_key"] == json!("proj-alpha"))
        .expect("proj-alpha row");
    let new_proj_alpha = alpha_row["_docID"].as_str().expect("new alpha docID");
    assert_ne!(new_proj_alpha, old_proj_alpha);
    assert_eq!(alpha_row["title"], json!("Alpha Architecture"));
    assert_eq!(alpha_row["embedding"].as_array().map(Vec::len), Some(256));
    let mut alpha_links: Vec<&str> = alpha_row["sources"]
        .as_array()
        .expect("alpha sources array")
        .iter()
        .filter_map(|s| s["link_key"].as_str())
        .collect();
    alpha_links.sort();
    assert_eq!(alpha_links, vec!["link-1", "link-2"]);

    let src_resp = exec_as(
        &promoted,
        &fixture.owner,
        "{ HistorySource { link_key _projectID project { _docID project_key } } }",
    )
    .await?;
    let src_rows = gents_protocol::graphql::graphql_rows_from_response(&src_resp, "HistorySource");
    assert_eq!(src_rows.len(), 3);
    let link1 = src_rows
        .iter()
        .find(|r| r["link_key"] == json!("link-1"))
        .expect("link-1 row");
    assert_eq!(link1["_projectID"], json!(new_proj_alpha));
    assert_eq!(link1["project"]["project_key"], json!("proj-alpha"));
    assert_eq!(link1["project"]["_docID"], json!(new_proj_alpha));

    grant_read_nac(&promoted, &fixture.owner, &reader).await?;
    let reader_proj = exec_as(&promoted, &reader, "{ ProjectHistory { project_key } }").await?;
    let reader_proj_rows =
        gents_protocol::graphql::graphql_rows_from_response(&reader_proj, "ProjectHistory");
    assert_eq!(reader_proj_rows.len(), 1);
    assert_eq!(reader_proj_rows[0]["project_key"], json!("proj-alpha"));
    let reader_src = exec_as(&promoted, &reader, "{ HistorySource { link_key } }").await?;
    let reader_src_rows =
        gents_protocol::graphql::graphql_rows_from_response(&reader_src, "HistorySource");
    assert_eq!(reader_src_rows.len(), 1);
    assert_eq!(reader_src_rows[0]["link_key"], json!("link-1"));

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
