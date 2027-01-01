use std::sync::Arc;

use gents_protocol::schemas::HomePolicyIds;

use super::super::*;
use super::legacy_fixtures::{
    create_legacy_pre_governed_home, legacy_rc8_household_policy_id, open_legacy_node,
};
use super::{actor_context, create_as, TestResult};
use crate::local::backend_protection::LINEAGE_VERSION;
use crate::local::home;
use crate::node_scope::ContextCalls as _;

const STOCK_RC8_CLIENT_AUTHORED_SUBMISSION_SDL: &str = r#"
type ClientAuthoredSubmission @policy(id: "$client_journal", resource: "journals") {
    submission_id: String
    client_did: String
    node_did: String
    ordinal: Int
    digest: String
    pending: Boolean
    payload: String
    prepared: String
}
"#;

async fn seed_stock_rc8_submission_home(
    key_seed: u8,
    pending: bool,
) -> TestResult<super::FreshTestHome> {
    let fixture = create_legacy_pre_governed_home(key_seed, 3).await?;
    let node_did = identity::Did::new(fixture.node.did())?;
    let household_id = legacy_rc8_household_policy_id();
    let nd = fixture.node.did();
    let ow = fixture.owner.as_str();

    let src = open_legacy_node(&fixture).await?;
    let owner_ctx = actor_context(ow);
    let sdl = HomePolicyIds::node_store().render(STOCK_RC8_CLIENT_AUTHORED_SUBMISSION_SDL);
    src.add_collection_as(&owner_ctx, &sdl).await?;

    let old_node = create_as(
        &src,
        &fixture.owner,
        "Node",
        &format!(
            r#"mutation {{ create_Node(input: {{ node_did: "{nd}", display_name: "RC8", enabled: true }}) {{ _docID }} }}"#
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

    let _sub = create_as(
        &src,
        &fixture.owner,
        "ClientAuthoredSubmission",
        &format!(
            r#"mutation {{ create_ClientAuthoredSubmission(input: {{ submission_id: "sub-1", client_did: "{ow}", node_did: "{nd}", ordinal: 1, digest: "sha256:abc", pending: {pending}, payload: "{{}}", prepared: "{{}}" }}) {{ _docID }} }}"#
        ),
    )
    .await?;

    drop(acp);
    src.shutdown().await?;
    drop(src);
    home::wait_for_engine_release(&fixture.data).await?;
    Ok(fixture)
}

#[nuclei::test]
async fn stock_rc8_client_authored_submission_without_withdrawn_succeeds_when_settled() -> TestResult
{
    let fixture = seed_stock_rc8_submission_home(94, false).await?;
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
    drop(lock);
    Ok(())
}

#[nuclei::test]
async fn stock_rc8_client_authored_submission_without_withdrawn_refuses_when_pending() -> TestResult
{
    let fixture = seed_stock_rc8_submission_home(95, true).await?;
    let lock = home::lock_store(&fixture.home, &fixture.data)?;
    let ctx = MigrationExecutionContext {
        store_key: Arc::new(fixture.key.clone_for_test()),
        node_identity: Arc::clone(&fixture.node),
        user_custody_held: true,
        unreachable_owner_policy: UnreachableOwnerPolicy::FailClosed,
    };
    let err = execute_staged_migration(&fixture.data, &lock, InvocationMode::ExplicitMigrate, &ctx)
        .await
        .expect_err("pending ClientAuthoredSubmission must refuse migration");
    match err {
        StoreMigrationError::UnsettledEphemeralWork {
            collection, count, ..
        } => {
            assert_eq!(collection, "ClientAuthoredSubmission");
            assert_eq!(count, 1);
        }
        other => panic!("expected UnsettledEphemeralWork, got {other:?}"),
    }
    drop(lock);
    Ok(())
}
