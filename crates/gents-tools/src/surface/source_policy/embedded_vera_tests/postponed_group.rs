use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context as _;
use gents_store::identity::NodeIdentity as _;
use gents_store::local::backend_protection::BackendProtectionError;
use gents_store::local::document_acp::{node_publication, DocumentAcp, Publication};
use gents_store::local::postponed_device_group::PostponedDeviceGroup;

use crate::test_support::vera_test_home::{Household, SETTLE_CEILING};

const STILL_OWING: Duration = Duration::from_secs(2);

/// What a closed device group leaves of the home: no check passed, no
/// publication as a member, no enrollment network and no registration of a
/// foreign creator's document.
async fn assert_closed(home: &Household, postponed: &PostponedDeviceGroup) -> anyhow::Result<()> {
    assert!(!postponed.passed());
    assert_eq!(
        node_publication(&home.node).await?,
        Publication::AwaitsTransportGrants
    );
    assert!(gents_p2p::p2p_reconcile::ensure_enrollment_network(
        &home.node,
        home.home.node.as_ref(),
        "shared home",
    )
    .await?
    .is_none());
    assert!(gents_store::local::document_acp::ensure_enrollment(
        &home.node,
        gents_store::local::document_acp::EnrollmentRequest::Offer
    )
    .await
    .is_err());
    let registration = home
        .node
        .database()
        .replica_registration()
        .context("a device with an account has no replica policy")?;
    let network = home
        .node
        .get_collection("Network")?
        .context("Network missing")?;
    let outsider = identity::Did::new(home.held_key("foreign").await?.did())?;
    let provider = home.node.document_acp();
    let rules = registration.ownership();
    assert!(!rules.is_own_actor("Network", &home.user_did));
    assert!(
        !rules
            .allows_foreign_registration(&network, &outsider, provider.as_ref())
            .await?
    );
    assert!(rules.creator_grants("Network", &outsider, "row").is_empty());
    Ok(())
}

fn postponed(home: &Household) -> anyhow::Result<Arc<PostponedDeviceGroup>> {
    gents_store::node_extension::attached::<PostponedDeviceGroup>(&home.node)
        .context("the device group check of a backup owing requests was not postponed")
}

#[tokio::test]
async fn a_backup_owing_requests_starts_closed_and_opens_once_they_clear() -> anyhow::Result<()> {
    let home = Household::open(DocumentAcp::Vera).await?;
    let account = home.as_user()?;
    let group = account
        .create_device_group(&home.user_did, &home.node_did)
        .await?;
    home.settled(&home.user_did, "device group creation")
        .await?;
    drop(account);

    let owing = Arc::new(AtomicBool::new(true));
    let home = home.reopen_for_replication_owing(owing.clone()).await?;
    let check = postponed(&home)?;
    assert_closed(&home, &check).await?;
    assert!(
        tokio::time::timeout(STILL_OWING, check.settle(&home.node))
            .await
            .is_err(),
        "the check ran while requests were owed"
    );
    assert_closed(&home, &check).await?;

    owing.store(false, Ordering::Release);
    tokio::time::timeout(SETTLE_CEILING, check.settle(&home.node)).await??;
    assert!(check.passed());
    assert_eq!(
        node_publication(&home.node).await?,
        Publication::Proceeds
    );
    let network = gents_p2p::p2p_reconcile::ensure_enrollment_network(
        &home.node,
        home.home.node.as_ref(),
        "shared home",
    )
    .await?
    .context("the admitted home did not publish its enrollment network")?;
    assert_eq!(network.admin_did, home.node_did.as_str());
    let registration = home
        .node
        .database()
        .replica_registration()
        .context("admitted device has no replica policy")?;
    let collection = home
        .node
        .get_collection("Network")?
        .context("Network missing")?;
    let outsider = identity::Did::new(home.held_key("foreign").await?.did())?;
    let provider = home.node.document_acp();
    let rules = registration.ownership();
    assert!(rules.is_own_actor("Network", &home.user_did));
    assert!(
        rules
            .allows_foreign_registration(&collection, &outsider, provider.as_ref())
            .await?
    );
    assert_eq!(
        rules.creator_grants("Network", &outsider, "row"),
        vec![
            acp::ReplicaGrant::new(
                "reader_manager",
                acp::Subject::entity_set("device_groups", &group, "member")
            ),
            acp::ReplicaGrant::new("writer", acp::Subject::entity(outsider.clone())),
        ]
    );
    home.shutdown().await?;
    Ok(())
}

#[tokio::test]
async fn a_device_outside_the_group_is_shut_out_when_the_postponed_check_runs() -> anyhow::Result<()>
{
    let home = Household::open(DocumentAcp::Vera).await?;
    let owing = Arc::new(AtomicBool::new(true));
    let home = home.reopen_for_replication_owing(owing.clone()).await?;
    let check = postponed(&home)?;
    assert_closed(&home, &check).await?;

    owing.store(false, Ordering::Release);
    let refused = tokio::time::timeout(SETTLE_CEILING, check.settle(&home.node)).await?;
    assert!(
        matches!(&refused, Err(BackendProtectionError::DeviceNotAdmitted(account)) if account == &home.user_did),
        "{refused:?}"
    );
    assert_closed(&home, &check).await?;
    home.shutdown().await?;
    Ok(())
}
