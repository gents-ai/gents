use std::sync::Arc;

use gents_protocol::schemas::{self, BuiltInPolicy, HomePolicyIds};

use super::super::*;
use super::{
    actor_context, create_actor_did, create_as, create_fresh_1_0_home, exec_as,
    grant_node_runtime_nac, grant_read_nac, open_encrypted_node, TestResult,
};
use crate::local::backend_protection::{write_provenance_marker_for_lineage, LINEAGE_VERSION};
use crate::local::document_acp::DocumentAcp;
use crate::local::storage_backend::StoreMemory;
use crate::local::store_key::persistent_builder;
use crate::node_scope::ContextCalls;

#[nuclei::test]
async fn synthetic_ownership_and_resource_migration_rebinds_collection_and_enforces_new_access(
) -> TestResult {
    let plan = policy_transition(false, true, false, AcpProvider::Local);
    assert_eq!(plan.policy_registration, PolicyRegistration::None);
    assert!(plan.rebind_collections);
    assert!(plan.re_register_documents);
    assert!(plan.rebuild_staged_store);
    assert_eq!(plan.signer, MigrationSigner::User);

    let fixture = create_fresh_1_0_home(51).await?;
    let delegated_reader = create_actor_did(&fixture.home, "delegated-reader").await?;
    let ids = HomePolicyIds::node_store();
    let policy_id = ids.id(BuiltInPolicy::Household);

    let source_node = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    grant_read_nac(&source_node, &fixture.owner, &delegated_reader).await?;

    let old_skill_doc = create_as(
        &source_node,
        &fixture.owner,
        "Skill",
        &format!(
            r#"mutation {{ create_Skill(input: {{ skill_id: "sk-1", node_did: "{}", name: "deploy", instructions: "keep-secret", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;

    source_node
        .document_acp()
        .add_actor_relationship(
            &fixture.owner,
            &delegated_reader,
            policy_id,
            "configuration",
            &old_skill_doc,
            "reader",
            &[],
        )
        .await?;
    let reader_before = exec_as(
        &source_node,
        &delegated_reader,
        "{ Skill { skill_id instructions } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&reader_before, "Skill")[0]
            ["instructions"],
        "keep-secret"
    );
    source_node.shutdown().await?;
    drop(source_node);

    let target_lineage = LINEAGE_VERSION + 1;
    begin_staged_migration(
        &fixture.data,
        LINEAGE_VERSION,
        target_lineage,
        ChangeKind::DocumentOwnershipOrResourceChange,
    )?;

    let key = &fixture.key;
    let node_did = fixture.node.did().to_owned();
    let owner = fixture.owner.clone();
    let reader = delegated_reader.clone();
    run_staged_migration::<_, _, Box<dyn std::error::Error + Send + Sync>>(
        &fixture.data,
        |source, stage| {
            let node_did = node_did.clone();
            let owner = owner.clone();
            let reader = reader.clone();
            async move {
                let src = open_encrypted_node(&source, key, &node_did).await?;
                let src_skills_resp = exec_as(
                    &src,
                    &owner,
                    "{ Skill { skill_id node_did name instructions enabled } }",
                )
                .await?;
                let src_skills =
                    gents_protocol::graphql::graphql_rows_from_response(&src_skills_resp, "Skill");
                assert_eq!(src_skills.len(), 1);
                src.shutdown().await?;
                drop(src);

                let staged = Arc::new(
                    persistent_builder(&stage, key, StoreMemory::SERVER)?
                        .with_node_identity_did(node_did.clone())
                        .with_node_acp_owner(owner.as_str())
                        .build()
                        .await?,
                );
                grant_node_runtime_nac(&staged, &owner, &node_did).await?;
                grant_read_nac(&staged, &owner, &reader).await?;
                let added_policy = staged
                    .add_dac_policy_with_counter_as(
                        &actor_context(&node_did),
                        BuiltInPolicy::Household.definition(),
                        0,
                    )
                    .await?;
                assert_eq!(added_policy, policy_id);

                let rebound_skill_sdl = ids.render(&schemas::SKILL.replacen(
                    "resource: \"configuration\"",
                    "resource: \"secret_configuration\"",
                    1,
                ));
                staged.add_collection(&rebound_skill_sdl).await?;

                let row = &src_skills[0];
                let _new_skill_doc = create_as(
                    &staged,
                    &owner,
                    "Skill",
                    &format!(
                        r#"mutation {{ create_Skill(input: {{ skill_id: "{}", node_did: "{}", name: "{}", instructions: "{}", enabled: {} }}) {{ _docID }} }}"#,
                        row["skill_id"].as_str().unwrap(),
                        row["node_did"].as_str().unwrap(),
                        row["name"].as_str().unwrap(),
                        row["instructions"].as_str().unwrap(),
                        row["enabled"].as_bool().unwrap()
                    ),
                )
                .await?;
                staged.shutdown().await?;
                drop(staged);

                let manifest = StoreManifest::for_migrated_store(
                    LINEAGE_VERSION,
                    target_lineage,
                    DocumentAcp::Local,
                    ManifestPolicyIds::from_home_policy_ids(ids),
                    "synthetic-v4-resource-rebind".to_owned(),
                );
                write_manifest(&stage, &manifest)?;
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

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    assert_eq!(
        promoted
            .get_collection(schemas::SKILL_NAME)?
            .unwrap()
            .policy
            .unwrap()
            .resource_name,
        "secret_configuration"
    );
    let owner_after = exec_as(
        &promoted,
        &fixture.owner,
        "{ Skill { skill_id instructions } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&owner_after, "Skill")[0]
            ["instructions"],
        "keep-secret"
    );
    let reader_after = exec_as(
        &promoted,
        &delegated_reader,
        "{ Skill { skill_id instructions } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&reader_after, "Skill").len(),
        0
    );
    promoted.shutdown().await?;

    finish_staged_migration(&fixture.data, true)?;
    Ok(())
}
