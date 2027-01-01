use std::sync::Arc;

use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};
use serde_json::json;

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{create_actor_did, create_as, exec_as, open_encrypted_node, TestResult};
use crate::identity::{provision_agent_identity, GrantSet};
use crate::local::home;
use crate::node_scope::ContextCalls as _;

#[nuclei::test]
async fn participant_enrollment_grant_rewrites_agent_invoker_tuples_and_preserves_nac() -> TestResult
{
    let fixture = create_legacy_pre_governed_home(95, 4).await?;
    let participant = create_actor_did(&fixture.home, "participant").await?;
    let agent_binding = provision_agent_identity(fixture.node.as_ref())?;
    let household_id = legacy_rc8_household_policy_id();
    let household_id = household_id.as_str();
    let owner_ctx =
        defra_core::RequestContext::default().with_identity(Some(fixture.owner.to_string()));
    let nd = fixture.node.did();
    let src = open_legacy_node(&fixture).await?;

    let grant_sdl = gents_protocol::schemas::NETWORK_ENROLLMENT_GRANT
        .replace(BuiltInPolicy::Household.placeholder(), household_id);
    src.add_collection_as(&owner_ctx, &grant_sdl).await?;
    for perm in GrantSet::ParticipantUser.permissions() {
        src.add_nac_actor_relationship_as(&owner_ctx, perm.as_str(), participant.as_str())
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
    let old_agent = create_as(
        &src,
        &fixture.owner,
        "Agent",
        &format!(
            r#"mutation {{ create_Agent(input: {{ agent_did: "{}", creation_nonce: "{}", node_did: "{nd}", display_name: "Shared", enabled: true }}) {{ _docID }} }}"#,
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
    acp.add_actor_relationship(
        &fixture.owner,
        &participant,
        household_id,
        "agents",
        &old_agent,
        "session_writer",
        &[],
    )
    .await?;
    let _grant = create_as(
        &src,
        &fixture.owner,
        "NetworkEnrollmentGrant",
        &format!(
            r#"mutation {{ create_NetworkEnrollmentGrant(input: {{ request_id: "req-p1", member_did: "{}", requested: ["agent-invoker:{old_agent}", "document-read"], tuples: ["agent-invoker:{old_agent}", "document-read"], granted_at: "2026-01-01T00:00:00Z", node_doc_id: "{old_node}" }}) {{ _docID }} }}"#,
            participant.as_str()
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
    assert_eq!(report.verify_outcome, VerifyOutcome::Passed);

    let promoted = open_encrypted_node(&fixture.data, &fixture.key, fixture.node.did()).await?;
    let agents = exec_as(&promoted, &fixture.owner, "{ Agent { _docID } }").await?;
    let new_agent = gents_protocol::graphql::graphql_rows_from_response(&agents, "Agent")[0]
        ["_docID"]
        .as_str()
        .unwrap()
        .to_owned();
    let grants = exec_as(
        &promoted,
        &fixture.owner,
        "{ NetworkEnrollmentGrant { requested tuples } }",
    )
    .await?;
    let row =
        &gents_protocol::graphql::graphql_rows_from_response(&grants, "NetworkEnrollmentGrant")[0];
    let expected = json!([format!("agent-invoker:{new_agent}"), "document-read"]);
    assert_eq!(row["requested"], expected);
    assert_eq!(row["tuples"], expected);
    for perm in GrantSet::ParticipantUser.permissions() {
        assert!(
            promoted
                .nac_manager()
                .check_permission(&participant, *perm)
                .await?
        );
    }
    let target_household_id = HomePolicyIds::node_store().id(BuiltInPolicy::Household);
    let rels = promoted
        .document_acp()
        .list_relationships(&fixture.owner, target_household_id, "agents", &new_agent)
        .await?;
    assert!(rels
        .iter()
        .any(|r| r.relation == "session_writer" && r.subject == participant.as_str()));
    promoted.shutdown().await?;
    drop(lock);
    Ok(())
}
