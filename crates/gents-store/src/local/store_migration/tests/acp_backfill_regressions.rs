use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{
    create_actor_did, create_as, exec_as, grant_agent_nac, open_encrypted_node, TestResult,
};
use crate::identity::provision_agent_identity;
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

#[nuclei::test]
async fn unauthorized_non_node_actor_tenant_is_refused_by_create_gate_preflight() -> TestResult {
    let fixture = create_legacy_pre_governed_home(91, 4).await?;
    let outsider = create_actor_did(&fixture.home, "forger").await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();

    let src = open_legacy_node(&fixture).await?;
    let owner_ctx = super::actor_context(fixture.owner.as_str());
    for perm in [
        acp::nac::NodePermission::CollectionGet,
        acp::nac::NodePermission::DocumentRead,
        acp::nac::NodePermission::DocumentUpdate,
    ] {
        src.add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), outsider.as_str())
            .await?;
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
    for rel in ["runtime_reader", "attestor"] {
        acp.add_actor_relationship(
            &fixture.owner,
            &node_did,
            &household_id,
            "nodes",
            &old_node,
            rel,
            &[],
        )
        .await?;
    }

    let forged_tenant = create_as(
        &src,
        &outsider,
        "Tenant",
        &format!(
            r#"mutation {{ create_Tenant(input: {{ tenant_id: "forged", node_did: "{nd}", display_name: "Forged", default_tenant: false, created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    acp.add_relationship(
        &outsider,
        acp::Subject::entity_set("nodes", &old_node, ""),
        &household_id,
        "tenants",
        &forged_tenant,
        "parent",
        &[],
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
    let err = execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
        .await
        .expect_err("unauthorized non-node actor Tenant must be refused by create-gate preflight");
    let msg = err.to_string();
    assert!(
        msg.contains("RefuseCreateGateDenied"),
        "expected RefuseCreateGateDenied, got: {msg}"
    );
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn lineage4_session_access_grant_drops_retired_enrollment_records_parent_and_migrates(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(92, 4).await?;
    let collaborator = create_actor_did(&fixture.home, "collab").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let agent_did = identity::Did::new(&agent_binding.agent_did)?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();
    let ag = agent_did.as_str();

    let src = open_legacy_node(&fixture).await?;
    grant_agent_nac(&src, &fixture.owner, ag).await?;

    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "Home", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let old_agent = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{ag}", creation_nonce: "{}", node_did: "{nd}", display_name: "Eng", enabled: true }}) {{ _docID }} }}"#,
            agent_binding.creation_nonce
        ),
    )
    .await?;
    let acp = src.document_acp();
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node, ""),
        &household_id,
        "agents",
        &old_agent,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "agents",
        &old_agent,
        "executor",
        &[],
    )
    .await?;

    let old_sess = create_as(
        &src,
        &fixture.owner,
        "AgentSession",
        &format!(
            r#"mutation {{ create_AgentSession(input: {{ session_id: "s-grant", node_did: "{nd}", requester_did: "{ow}", agent_did: "{ag}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("agents", &old_agent, ""),
        &household_id,
        "sessions",
        &old_sess,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &agent_did,
        &household_id,
        "sessions",
        &old_sess,
        "working_agent",
        &[],
    )
    .await?;

    let old_grant = create_as(
        &src,
        &fixture.owner,
        "SessionAccessGrant",
        &format!(
            r#"mutation {{ create_SessionAccessGrant(input: {{ session_doc_id: "{old_sess}", node_did: "{nd}", session_id: "s-grant", agent_did: "{ag}", subject_did: "{}", role: "reader", granted_by_did: "{ow}", granted_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#,
            collaborator.as_str()
        ),
    )
    .await?;
    acp.add_relationship(
        &fixture.owner,
        acp::Subject::entity_set("nodes", &old_node, ""),
        &household_id,
        "enrollment_records",
        &old_grant,
        "parent",
        &[],
    )
    .await?;
    acp.add_actor_relationship(
        &fixture.owner,
        &collaborator,
        &household_id,
        "enrollment_records",
        &old_grant,
        "reader",
        &[],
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
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await?
            .expect("migration report");
    assert_eq!(report.from_lineage, 4);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let target_household = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let grants = exec_as(
        &promoted,
        &fixture.owner,
        "{ SessionAccessGrant { _docID _filed_underID subject_did role } }",
    )
    .await?;
    let grant_rows =
        gents_protocol::graphql::graphql_rows_from_response(&grants, "SessionAccessGrant");
    assert_eq!(grant_rows.len(), 1);
    assert_eq!(grant_rows[0]["subject_did"], collaborator.as_str());
    assert!(!grant_rows[0]["_filed_underID"]
        .as_str()
        .unwrap_or("")
        .is_empty());
    let new_grant_id = grant_rows[0]["_docID"].as_str().unwrap();
    let grant_rels = promoted
        .document_acp()
        .list_relationships(
            &fixture.owner,
            target_household,
            "session_access_grants",
            new_grant_id,
        )
        .await?;
    assert!(grant_rels
        .iter()
        .any(|r| r.relation == "reader" && r.subject == collaborator.as_str()));
    assert!(!grant_rels.iter().any(|r| r.relation == "parent"));

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn pre_attestor_rc8_node_backfills_attestor_and_tenant_creator_without_node_admin(
) -> TestResult {
    let fixture = create_legacy_pre_governed_home(93, 3).await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();

    let src = open_legacy_node(&fixture).await?;
    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "PreAttestor", enabled: true }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    let acp = src.document_acp();
    acp.add_actor_relationship(
        &fixture.owner,
        &node_did,
        &household_id,
        "nodes",
        &old_node,
        "runtime_reader",
        &[],
    )
    .await?;

    let old_tenant = create_as(
        &src,
        &node_did,
        "Tenant",
        &format!(
            r#"mutation {{ create_Tenant(input: {{ tenant_id: "default", node_did: "{nd}", display_name: "Default", default_tenant: true, created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        ),
    )
    .await?;
    acp.add_relationship(
        &node_did,
        acp::Subject::entity_set("nodes", &old_node, ""),
        &household_id,
        "tenants",
        &old_tenant,
        "parent",
        &[],
    )
    .await?;
    for rel in ["tenant_owner", "mailbox_recipient"] {
        acp.add_actor_relationship(
            &node_did,
            &fixture.owner,
            &household_id,
            "tenants",
            &old_tenant,
            rel,
            &[],
        )
        .await?;
    }

    let _old_owed = create_as(
        &src,
        &node_did,
        "OwedDelivery",
        &format!(
            r#"mutation {{ create_OwedDelivery(input: {{ delivery_key: "od-pre", node_did: "{nd}", point: "request_terminal", plugin: "demo", subject_kind: "Node", subject_id: "n1", subject_doc_id: "{old_node}", subject_node_did: "{nd}", actor_did: "{ow}", runner_did: "{nd}", terminal_state: "completed", occurred_at: "2026-01-01T00:00:07Z", settlement: "pending", created_at: "2026-01-01T00:00:07Z" }}) {{ _docID }} }}"#
        ),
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
        execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
            .await?
            .expect("migration report");
    assert_eq!(report.from_lineage, 3);
    assert_eq!(report.to_lineage, LINEAGE_VERSION);
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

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
        promoted_acp
            .check_named_permission(&node_did, "attest", target_household, "nodes", &new_node_id)
            .await?
    );
    assert!(
        !promoted_acp
            .check_named_permission(&node_did, "update", target_household, "nodes", &new_node_id)
            .await?
    );
    assert!(
        !promoted_acp
            .check_named_permission(&node_did, "delete", target_household, "nodes", &new_node_id)
            .await?
    );

    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
