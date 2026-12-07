//! A shared home's device records its part around every switch and starts
//! in the part its node's term holds: after a handover, after a process that
//! ended between Vera's switch and the record's write, after a takeover Vera
//! never accepted, and after a handover that never issued a certificate.

use defra_node::Node;

use super::super::pairing::tests::{Paired, POLICY};
use super::super::switch::{begin_follow, follow, take_over};
use super::super::{hand_over, recorded_deployment, SharedDevice, VeraConnection};
use super::{begin, settle, start_part, Part, Pending, PendingSwitch, Settle, Start};
use crate::test_support::found_on_node;
use crate::test_support::shared_home::DeviceHome;

#[test]
fn where_a_start_begins_matches_the_lean_model() {
    gents_lean_vocab::families::device_role_start_part::replay::<Part, Pending>(|input| {
        start_part(input.recorded, input.pending)
    });
}

#[test]
fn how_a_start_settles_matches_the_lean_model() {
    gents_lean_vocab::families::device_role_settle::replay::<Part, Pending, Settle, Start>(
        |input| settle(input.recorded, input.pending, input.start),
    );
}

async fn is_active(node: &Node) -> bool {
    node.embedded_vera()
        .expect("the home runs its node")
        .is_active()
        .await
}

/// The part the home at `home` records, and whether a switch is pending.
fn recorded(home: &DeviceHome) -> anyhow::Result<(Part, bool)> {
    let deployment = recorded_deployment(&home.data)?.expect("a shared home's record");
    let part = match deployment.connection {
        VeraConnection::Shared {
            device: SharedDevice::Active,
            ..
        } => Part::Active,
        VeraConnection::Shared {
            device: SharedDevice::Backup { .. },
            ..
        } => Part::Backup,
        connection => anyhow::bail!("not a device of a shared home: {connection:?}"),
    };
    Ok((part, deployment.pending.is_some()))
}

/// The certificate of a handover from the active device to the backup,
/// approved by both.
async fn handed_over(paired: &Paired) -> anyhow::Result<vera_embedded::TermCertificate> {
    let backup_key = paired.key_of(&paired.backup_home)?;
    paired.connected().await?;
    Ok(hand_over(
        &paired.active,
        &backup_key,
        paired
            .backup
            .embedded_vera()
            .expect("the backup runs its node"),
        None,
    )
    .await?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn after_a_handover_each_device_restarts_in_the_part_it_took() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let genesis = paired
        .active
        .embedded_vera()
        .expect("active node")
        .genesis_id();
    let original_policy = add_policy(&paired.active, POLICY).await?;
    wait_for_policy(&paired.backup, &original_policy).await;
    let certificate = handed_over(&paired).await?;
    take_over(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        certificate.clone(),
    )
    .await?;
    follow(&paired.active_home.data, &paired.active, certificate).await?;
    assert_eq!(recorded(&paired.backup_home)?, (Part::Active, false));
    assert_eq!(recorded(&paired.active_home)?, (Part::Backup, false));

    let paired = paired.restart(true).await?;
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    for node in [&paired.active, &paired.backup] {
        assert_eq!(
            node.embedded_vera().expect("embedded node").genesis_id(),
            genesis
        );
    }
    let validator = paired.backup.vera_acp().expect("Vera access control");
    assert!(validator.get_policy(&original_policy).await?.is_some());
    let next_policy = add_policy(
        &paired.backup,
        &POLICY.replacen("name: paired", "name: switched", 1),
    )
    .await?;
    wait_for_policy(&paired.active, &next_policy).await;
    paired.stop().await
}

async fn add_policy(node: &Node, policy: &str) -> anyhow::Result<String> {
    let acp = node.vera_acp().expect("Vera access control");
    let actor = acp.self_did().expect("actor");
    Ok(acp.add_policy(&actor, policy, None).await?)
}

async fn wait_for_policy(node: &Node, policy: &str) {
    let acp = node.vera_acp().expect("Vera access control");
    found_on_node(
        node,
        "the backup reads the validator's policy",
        async || acp.get_policy(policy).await.ok().flatten().map(|_| ()),
    )
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_switch_whose_part_was_never_recorded_restarts_in_the_part_vera_holds(
) -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let certificate = handed_over(&paired).await?;
    begin(&paired.backup_home.data, PendingSwitch::Active)?;
    paired
        .backup
        .take_over_embedded_vera(paired.backup_keys()?, certificate.clone())
        .await?;
    begin_follow(&paired.active_home.data, &certificate).await?;
    paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .follow(certificate)
        .await?;
    assert_eq!(recorded(&paired.backup_home)?, (Part::Backup, true));
    assert_eq!(recorded(&paired.active_home)?, (Part::Active, true));

    let paired = paired.restart(true).await?;
    assert!(
        is_active(&paired.backup).await,
        "the device Vera made active starts active"
    );
    assert!(!is_active(&paired.active).await);
    assert_eq!(recorded(&paired.backup_home)?, (Part::Active, false));
    assert_eq!(recorded(&paired.active_home)?, (Part::Backup, false));
    paired.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_takeover_vera_never_accepted_restarts_as_the_backup_it_was() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    begin(&paired.backup_home.data, PendingSwitch::Active)?;

    let paired = paired.restart(false).await?;
    assert!(is_active(&paired.active).await && !is_active(&paired.backup).await);
    assert_eq!(recorded(&paired.backup_home)?, (Part::Backup, false));
    paired.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_device_another_holds_a_later_term_than_restarts_as_its_backup() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let certificate = handed_over(&paired).await?;
    take_over(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        certificate.clone(),
    )
    .await?;
    paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .follow(certificate)
        .await?;
    assert_eq!(recorded(&paired.active_home)?, (Part::Active, false));

    let paired = paired.restart(true).await?;
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    assert_eq!(recorded(&paired.active_home)?, (Part::Backup, false));
    paired.stop().await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handover_that_issued_no_certificate_is_undone_at_start() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    paired.connected().await?;
    paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .hand_over(&super::super::embedded_vera::device_key(&backup_key)?)
        .await?;

    let paired = paired.restart(false).await?;
    assert!(is_active(&paired.active).await && !is_active(&paired.backup).await);
    assert_eq!(recorded(&paired.active_home)?, (Part::Active, false));
    paired.stop().await
}
