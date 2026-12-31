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
async fn synthetic_policy_id_migration_carries_documents_and_acp_across_policy_change() -> TestResult
{
    let plan = policy_transition(true, false, false, AcpProvider::Local);
    assert_eq!(plan.policy_registration, PolicyRegistration::NodeCounter);
    assert!(plan.rebind_collections);
    assert!(plan.re_register_documents);
    assert!(plan.rebuild_staged_store);
    assert_eq!(plan.signer, MigrationSigner::User);

    let fixture = create_fresh_1_0_home(41).await?;
    let authorized_admin = create_actor_did(&fixture.home, "authorized-admin").await?;
    let outsider = create_actor_did(&fixture.home, "outsider").await?;
    let old_ids = HomePolicyIds::node_store();
    let old_policy_id = old_ids.id(BuiltInPolicy::Household);

    let source_node = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    grant_read_nac(&source_node, &fixture.owner, &authorized_admin).await?;
    grant_read_nac(&source_node, &fixture.owner, &outsider).await?;

    let old_node_doc = create_as(
        &source_node,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "Household Root", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;
    let old_agent_doc = create_as(
        &source_node,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "did:key:z6MkAgentOne", creation_nonce: "nonce-1", node_did: "{}", display_name: "Engineer", enabled: true }}) {{ _docID }} }}"#,
            fixture.node.did()
        ),
    )
    .await?;

    let acp = source_node.document_acp();
    acp.add_actor_relationship(
        &fixture.owner,
        &authorized_admin,
        old_policy_id,
        "nodes",
        &old_node_doc,
        "administrator",
        &[],
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node_doc, ""),
        old_policy_id,
        "agents",
        &old_agent_doc,
        "parent",
        &[],
    )
    .await?;

    let admin_before = exec_as(
        &source_node,
        &authorized_admin,
        "{ Agent { agent_did display_name } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&admin_before, "Agent")[0]
            ["display_name"],
        "Engineer"
    );
    let outsider_before = exec_as(
        &source_node,
        &outsider,
        "{ Agent { agent_did display_name } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&outsider_before, "Agent").len(),
        0
    );
    drop(acp);
    source_node.shutdown().await?;
    drop(source_node);

    let new_household_policy = format!(
        "{}\n  - name: synthetic_v4_extension\n    relations:\n      - name: parent\n        types: [nodes]\n    permissions:\n      - name: read\n        expr: parent->read\n",
        schemas::AGENT_OWNERSHIP_POLICY
    );
    let target_lineage = LINEAGE_VERSION + 1;
    begin_staged_migration(
        &fixture.data,
        LINEAGE_VERSION,
        target_lineage,
        ChangeKind::PolicyIdOrRuleChange,
    )?;

    let key = &fixture.key;
    let node_did = fixture.node.did().to_owned();
    let owner = fixture.owner.clone();
    let admin = authorized_admin.clone();
    let outsider_did = outsider.clone();
    run_staged_migration::<_, _, Box<dyn std::error::Error + Send + Sync>>(
        &fixture.data,
        |source, stage| {
            let node_did = node_did.clone();
            let owner = owner.clone();
            let admin = admin.clone();
            let outsider_did = outsider_did.clone();
            let new_household_policy = new_household_policy.clone();
            async move {
                let src = open_encrypted_node(&source, key, &node_did).await?;
                let src_nodes_resp =
                    exec_as(&src, &owner, "{ Node { node_did display_name enabled } }").await?;
                let src_nodes =
                    gents_protocol::graphql::graphql_rows_from_response(&src_nodes_resp, "Node");
                assert_eq!(src_nodes.len(), 1);
                let src_agents_resp = exec_as(
                    &src,
                    &owner,
                    "{ Agent { agent_did creation_nonce node_did display_name enabled } }",
                )
                .await?;
                let src_agents =
                    gents_protocol::graphql::graphql_rows_from_response(&src_agents_resp, "Agent");
                assert_eq!(src_agents.len(), 1);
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
                grant_read_nac(&staged, &owner, &admin).await?;
                grant_read_nac(&staged, &owner, &outsider_did).await?;

                let new_policy_id = staged
                    .add_dac_policy_with_counter_as(
                        &actor_context(&node_did),
                        &new_household_policy,
                        0,
                    )
                    .await?;
                assert_ne!(new_policy_id, old_policy_id);

                let render_new = |sdl: &str| {
                    sdl.replace(
                        &format!("id: \"{}\"", BuiltInPolicy::Household.placeholder()),
                        &format!("id: \"{new_policy_id}\""),
                    )
                };
                staged
                    .add_collection(&format!(
                        "{}\n{}",
                        render_new(schemas::NODE),
                        render_new(schemas::AGENT)
                    ))
                    .await?;

                let node_row = &src_nodes[0];
                let new_node_doc = create_as(
                    &staged,
                    &owner,
                    "Node",
                    &format!(
                        r#"mutation {{ create_Node(input: {{ node_did: "{}", display_name: "{}", enabled: {} }}) {{ _docID }} }}"#,
                        node_row["node_did"].as_str().unwrap(),
                        node_row["display_name"].as_str().unwrap(),
                        node_row["enabled"].as_bool().unwrap()
                    ),
                )
                .await?;
                let agent_row = &src_agents[0];
                let new_agent_doc = create_as(
                    &staged,
                    &owner,
                    "Agent",
                    &format!(
                        r#"mutation {{ create_Agent(input: {{ agent_did: "{}", creation_nonce: "{}", node_did: "{}", display_name: "{}", enabled: {} }}) {{ _docID }} }}"#,
                        agent_row["agent_did"].as_str().unwrap(),
                        agent_row["creation_nonce"].as_str().unwrap(),
                        agent_row["node_did"].as_str().unwrap(),
                        agent_row["display_name"].as_str().unwrap(),
                        agent_row["enabled"].as_bool().unwrap()
                    ),
                )
                .await?;

                let stage_acp = staged.document_acp();
                stage_acp
                    .add_actor_relationship(
                        &owner,
                        &admin,
                        &new_policy_id,
                        "nodes",
                        &new_node_doc,
                        "administrator",
                        &[],
                    )
                    .await?;
                stage_acp
                    .add_relationship(
                        &owner,
                        acp::Subject::entity_set("nodes", &new_node_doc, ""),
                        &new_policy_id,
                        "agents",
                        &new_agent_doc,
                        "parent",
                        &[],
                    )
                    .await?;

                let staged_admin = exec_as(&staged, &admin, "{ Agent { display_name } }").await?;
                assert_eq!(
                    gents_protocol::graphql::graphql_rows_from_response(&staged_admin, "Agent")
                        .len(),
                    1
                );
                let staged_outsider =
                    exec_as(&staged, &outsider_did, "{ Agent { display_name } }").await?;
                assert_eq!(
                    gents_protocol::graphql::graphql_rows_from_response(&staged_outsider, "Agent")
                        .len(),
                    0
                );
                drop(stage_acp);
                staged.shutdown().await?;
                drop(staged);

                let mut migrated_ids = ManifestPolicyIds::from_home_policy_ids(old_ids);
                migrated_ids.household = new_policy_id;
                let manifest = StoreManifest::for_migrated_store(
                    LINEAGE_VERSION,
                    target_lineage,
                    DocumentAcp::Local,
                    migrated_ids,
                    "synthetic-v4-policy-fingerprint".to_owned(),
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

    let manifest = read_manifest(&fixture.data)?.expect("v4 manifest");
    assert_ne!(manifest.policy_ids.household, old_policy_id);
    assert_eq!(manifest.migrated_from, Some(LINEAGE_VERSION));

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let agent_collection = promoted.get_collection(schemas::AGENT_NAME)?.unwrap();
    assert_eq!(
        agent_collection.policy.as_ref().unwrap().id,
        manifest.policy_ids.household
    );
    let admin_after = exec_as(
        &promoted,
        &authorized_admin,
        "{ Agent { agent_did display_name } }",
    )
    .await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&admin_after, "Agent")[0]
            ["display_name"],
        "Engineer"
    );
    let outsider_after =
        exec_as(&promoted, &outsider, "{ Agent { agent_did display_name } }").await?;
    assert_eq!(
        gents_protocol::graphql::graphql_rows_from_response(&outsider_after, "Agent").len(),
        0
    );
    promoted.shutdown().await?;

    finish_staged_migration(&fixture.data, true)?;
    Ok(())
}
