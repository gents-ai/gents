//! The active device hands a shared home to a backup that answers when it
//! quits and stays active when none does; a backup takes the home over once
//! the active device is gone, approved by another backup or, on the last
//! device, by the account key.

use std::sync::Arc;
use std::time::Duration;

use defra_node::Node;

use super::{
    active_gone, after_delivery, chosen, leads, leave, on_leave, request_follow_route,
    take_over_when_gone, with_transport, AfterDelivery, Candidate, Delivery, Eligibility, Leave,
    Moved,
};
use crate::pairing::tests::{request, Paired};
use crate::test_support::device_peers::{GonePeer, HomePeer};
use crate::test_support::shared_home::{free_listen, node_identity, DeviceHome};
use crate::{pair_device, DevicePeer, HomeDesk};

#[test]
fn the_decisions_of_a_switch_nobody_asked_for_match_the_lean_model() {
    use gents_lean_vocab::families as f;
    f::device_switch_try_follow::replay(|input| {
        crate::switch::try_follow(
            input.unique_active,
            input.names_peer,
            input.newer,
            input.supersedes_handover,
            input.settled,
        )
    });
    f::device_switch_on_leave::replay::<Leave>(|input| on_leave(input.backup_answers));
    f::device_switch_active_gone::replay(|input| active_gone(input.stale, input.answers));
    f::device_switch_after_delivery::replay::<AfterDelivery, Delivery>(|input| {
        after_delivery(input.delivery)
    });
    f::device_switch_request_follow_route::replay::<Delivery>(|input| {
        request_follow_route(input.delivery)
    });
    f::device_switch_transport_ready::replay(|input| {
        crate::terms::transport_ready(input.binding_certified, input.credential_loaded)
    });
    f::device_switch_with_transport::replay::<Eligibility>(|input| {
        with_transport(input.eligibility, input.transport_ready)
    });
}

fn candidate(key: u64, height: u64, eligibility: Eligibility) -> Candidate<u64> {
    Candidate {
        key,
        height,
        eligibility,
    }
}

#[test]
fn the_device_a_switch_moves_to_matches_the_lean_model() {
    use gents_lean_vocab::families as f;
    f::device_switch_chosen::replay::<Eligibility>(|input| {
        let candidates: Vec<_> = input
            .candidates
            .iter()
            .map(|c| candidate(c.key, c.height, c.eligibility))
            .collect();
        chosen(&candidates).map(|c| f::device_switch_chosen::Candidate {
            key: c.key,
            height: c.height,
            eligibility: c.eligibility,
        })
    });
    f::device_switch_leads::replay::<Eligibility>(|input| {
        let others: Vec<_> = input
            .others
            .iter()
            .map(|c| candidate(c.key, c.height, c.eligibility))
            .collect();
        leads(
            &candidate(input.own.key, input.own.height, input.own.eligibility),
            &others,
        )
    });
}

async fn is_active(node: &Node) -> bool {
    node.embedded_vera()
        .expect("the home runs its node")
        .is_active()
        .await
}

fn peer(home: &DeviceHome, node: &Arc<Node>) -> anyhow::Result<Arc<dyn DevicePeer>> {
    let desk = HomeDesk::open(&home.data, &home.key)?.expect("a shared home");
    desk.attach(node);
    Ok(Arc::new(HomePeer::new(desk)))
}

#[nuclei::test(threads = 4)]
async fn quitting_hands_the_home_to_a_backup_that_answers() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    paired.connected().await?;
    let backup = peer(&paired.backup_home, &paired.backup)?;
    let moved = leave(
        &paired.active_home.data,
        &paired.active,
        std::slice::from_ref(&backup),
        None,
    )
    .await?;
    assert_eq!(moved, Moved::To(backup.key().to_owned()));
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    let paired = paired.restart(true).await?;
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn a_certified_backup_needs_to_load_its_transport_before_it_can_take_over(
) -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let backup = peer(&paired.backup_home, &paired.backup)?;
    assert!(backup.standing().await?.takeover_ready);
    paired.enroll_transport().await?;
    assert!(!backup.standing().await?.takeover_ready);
    assert_eq!(
        leave(&paired.active_home.data, &paired.active, &[backup], None).await?,
        Moved::Stayed
    );
    assert!(is_active(&paired.active).await);
    assert!(matches!(
        crate::terms::account_takeover_change(&paired.backup).await,
        Err(crate::DocumentAcpError::NotMoved(_))
    ));
    let hosted = paired.backup.embedded_vera().expect("backup Vera");
    let change = hosted.takeover_change().await?;
    let backup = peer(&paired.backup_home, &paired.backup)?;
    assert!(matches!(
        backup.approve_term(&change).await,
        Err(crate::ApprovalError::Refused(_))
    ));
    let paired = paired.restart(false).await?;
    let backup = peer(&paired.backup_home, &paired.backup)?;
    assert!(backup.standing().await?.takeover_ready);
    let moved = leave(
        &paired.active_home.data,
        &paired.active,
        std::slice::from_ref(&backup),
        None,
    )
    .await?;
    assert_eq!(moved, Moved::To(backup.key().to_owned()));
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    let paired = paired.restart(true).await?;
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    let former = HomeDesk::open(&paired.active_home.data, &paired.active_home.key)?
        .expect("former active has a home desk");
    former.attach(&paired.active);
    let holder = paired.key_of(&paired.backup_home)?;
    let hosted = paired.active.embedded_vera().expect("former holder Vera");
    assert!(
        hosted.term_certificate().await?.is_none(),
        "the switch used hybrid authorization"
    );
    assert_eq!(former.active_peer_key().await?, Some(holder.clone()));
    let old_peer_address = "old peer address";
    crate::devices::DeviceList::of(&paired.active_home.data)
        .remember_peer_address(paired.backup_home.identity.did(), old_peer_address.into())?;
    let new_address = free_listen()?;
    former
        .refresh_peer_address(
            holder.clone(),
            "new peer address".into(),
            Some(new_address),
            1,
            move |held| held == old_peer_address,
        )
        .await?;
    let deployment =
        gents_store::local::document_acp::recorded_deployment(&paired.active_home.data)?
            .expect("former holder deployment");
    assert!(deployment
        .devices
        .iter()
        .any(|device| device.key == holder && device.address == new_address));
    assert!(
        matches!(deployment.connection, gents_store::local::document_acp::VeraConnection::Shared { device: gents_store::local::document_acp::SharedDevice::Backup { active }, .. } if active != new_address)
    );
    assert_eq!(former.active_peer_key().await?, Some(holder));
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn quitting_with_no_backup_that_answers_keeps_the_home_active() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let gone: Arc<dyn DevicePeer> = Arc::new(GonePeer(paired.key_of(&paired.backup_home)?));
    let moved = leave(&paired.active_home.data, &paired.active, &[gone], None).await?;
    assert_eq!(moved, Moved::Stayed);
    assert!(is_active(&paired.active).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn only_an_active_reply_from_the_holder_prevents_takeover() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let active_responder = peer(&paired.active_home, &paired.active)?;
    assert!(active_responder.standing().await?.active);
    let stayed = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(active_responder.as_ref()),
        &[],
        Some((&paired.owner, &account)),
        Duration::ZERO,
    )
    .await?;
    assert_eq!(stayed, Moved::Stayed);

    // A peer that answers with `standing.active == false` (for instance a
    // former active that already demoted to backup) must not block takeover.
    paired.active.shutdown().await?;
    let non_active_responder = peer(&paired.backup_home, &paired.backup)?;
    assert!(!non_active_responder.standing().await?.active);
    let moved = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(non_active_responder.as_ref()),
        &[],
        Some((&paired.owner, &account)),
        Duration::ZERO,
    )
    .await?;
    assert_eq!(moved, Moved::To(paired.key_of(&paired.backup_home)?));
    paired.backup.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn the_last_device_takes_a_home_whose_active_device_is_gone_with_the_account_key(
) -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let gone = GonePeer(paired.key_of(&paired.active_home)?);
    let without_account = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(&gone),
        &[],
        None,
        Duration::ZERO,
    )
    .await;
    assert!(
        without_account.is_err(),
        "without the account the last device does not take over: {without_account:?}"
    );
    paired.active.shutdown().await?;
    let moved = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(&gone),
        &[],
        Some((&paired.owner, &account)),
        Duration::ZERO,
    )
    .await?;
    assert!(matches!(moved, Moved::To(_)), "{moved:?}");
    assert!(is_active(&paired.backup).await);
    paired.backup.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn an_answering_active_device_is_not_taken_over() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let active = peer(&paired.active_home, &paired.active)?;
    let moved = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(active.as_ref()),
        &[],
        Some((&paired.owner, &account)),
        Duration::ZERO,
    )
    .await?;
    assert_eq!(moved, Moved::Stayed);
    assert!(is_active(&paired.active).await && !is_active(&paired.backup).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn two_backups_take_over_a_home_whose_active_device_is_gone() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let third_dir = tempfile::tempdir()?;
    let third_home = DeviceHome::new(
        third_dir.path(),
        "third",
        41,
        node_identity(third_dir.path(), "third.key").await?,
    )
    .await?;
    let pairing = pair_device(
        &paired.active_home.data,
        &paired.active,
        &paired.owner,
        &request(
            third_home.identity.did(),
            Some(third_home.reserve_listen()?),
        ),
    )
    .await?;
    let third_key = pairing.device_key();
    third_home.create_paired(pairing).await?;
    let (third, _) = third_home.serve().await?;
    paired.lists(&paired.backup, &third_key).await;
    paired.enrolls_backup(&third_home, &third).await?;
    let gone = GonePeer(paired.key_of(&paired.active_home)?);
    paired.active.shutdown().await?;

    let devices = [(&paired.backup_home, &paired.backup), (&third_home, &third)];
    let mut moved = Vec::new();
    for (own, other) in [(0, 1), (1, 0)] {
        let (home, node) = devices[own];
        let (other_home, other_node) = devices[other];
        moved.push(
            take_over_when_gone(
                &home.data,
                node,
                &home.key,
                Some(&gone),
                &[peer(other_home, other_node)?],
                None,
                Duration::ZERO,
            )
            .await?,
        );
        if moved.last() != Some(&Moved::Stayed) {
            break;
        }
    }
    assert!(
        moved.iter().any(|moved| matches!(moved, Moved::To(_))),
        "one backup leads and the other approves: {moved:?}"
    );
    assert!(is_active(&paired.backup).await != is_active(&third).await);
    third.shutdown().await?;
    paired.backup.shutdown().await?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn unconfirmed_handover_stays_fenced_and_redelivers_journaled_certificate(
) -> anyhow::Result<()> {
    use crate::test_support::device_peers::UnconfirmedTakeoverPeer;
    let paired = Paired::start().await?;
    paired.connected().await?;

    let unconfirmed_desk = HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
        .expect("backup home has a desk");
    unconfirmed_desk.attach(&paired.backup);
    let unconfirmed_peer: Arc<dyn DevicePeer> =
        Arc::new(UnconfirmedTakeoverPeer::new(unconfirmed_desk));

    let moved = leave(
        &paired.active_home.data,
        &paired.active,
        std::slice::from_ref(&unconfirmed_peer),
        None,
    )
    .await?;
    assert_eq!(moved, Moved::To(unconfirmed_peer.key().to_owned()));
    assert!(
        !is_active(&paired.active).await,
        "outgoing active device must stay fenced as backup after unconfirmed delivery"
    );
    assert!(
        super::role::pending_handover(&paired.active_home.data)?.is_some(),
        "unconfirmed handover must retain its journaled certificate for redelivery"
    );

    // Once the successor is reachable again, redelivery promotes it and clears the journal.
    let active_desk = HomeDesk::open(&paired.active_home.data, &paired.active_home.key)?
        .expect("active home has a desk");
    active_desk.attach(&paired.active);
    let real_backup = peer(&paired.backup_home, &paired.backup)?;
    active_desk
        .redeliver_pending_handover(std::slice::from_ref(&real_backup))
        .await?;
    assert!(
        is_active(&paired.backup).await,
        "redelivered handover certificate must promote the successor"
    );
    assert!(
        super::role::pending_handover(&paired.active_home.data)?.is_none(),
        "confirmed redelivery must clear the journaled handover"
    );

    // The newly promoted backup (which started with DevicePart::Backup in its list)
    // must be able to pair a 3rd device, and pairing a 4th distinct device must be refused.
    let third_dir = tempfile::tempdir()?;
    let third_home = DeviceHome::new(
        third_dir.path(),
        "third",
        51,
        node_identity(third_dir.path(), "third.key").await?,
    )
    .await?;
    let third_pairing = pair_device(
        &paired.backup_home.data,
        &paired.backup,
        &paired.owner,
        &request(
            third_home.identity.did(),
            Some(third_home.reserve_listen()?),
        ),
    )
    .await?;
    assert_eq!(third_pairing.devices().len(), 3);

    let fourth_dir = tempfile::tempdir()?;
    let fourth_id = node_identity(fourth_dir.path(), "fourth.key").await?;
    let fourth_err = pair_device(
        &paired.backup_home.data,
        &paired.backup,
        &paired.owner,
        &request(fourth_id.did(), Some(free_listen()?)),
    )
    .await
    .expect_err("a 4th distinct device must be refused to preserve intersecting 2-of-3 quorums");
    assert!(
        matches!(fourth_err, crate::DocumentAcpError::TooManyDevices),
        "expected TooManyDevices for 4th device, got {fourth_err:?}"
    );

    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn an_unconfirmed_hybrid_handover_keeps_the_certificate_for_redelivery() -> anyhow::Result<()>
{
    use crate::test_support::device_peers::UnconfirmedTakeoverPeer;
    let paired = Paired::start().await?;
    paired.enroll_transport().await?;
    let paired = paired.restart(false).await?;
    paired.connected().await?;
    let desk = HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
        .expect("backup home has a desk");
    desk.attach(&paired.backup);
    let unconfirmed: Arc<dyn DevicePeer> = Arc::new(UnconfirmedTakeoverPeer::new(desk));

    let moved = leave(
        &paired.active_home.data,
        &paired.active,
        std::slice::from_ref(&unconfirmed),
        None,
    )
    .await?;
    assert_eq!(moved, Moved::To(unconfirmed.key().to_owned()));
    assert!(!is_active(&paired.active).await);
    let pending =
        super::role::pending_handover(&paired.active_home.data)?.expect("retained certificate");
    let authorization: vera_embedded::TermAuthorization =
        serde_json::from_value(pending.certificate)?;
    assert!(matches!(
        authorization,
        vera_embedded::TermAuthorization::Hybrid(_)
    ));

    let outgoing = HomeDesk::open(&paired.active_home.data, &paired.active_home.key)?
        .expect("outgoing home has a desk");
    outgoing.attach(&paired.active);
    outgoing
        .redeliver_pending_handover(&[peer(&paired.backup_home, &paired.backup)?])
        .await?;
    assert!(is_active(&paired.backup).await);
    assert!(super::role::pending_handover(&paired.active_home.data)?.is_none());
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn signed_refusal_from_active_prevents_takeover() -> anyhow::Result<()> {
    use crate::test_support::device_peers::SignedRefusalPeer;
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let skewed_active = SignedRefusalPeer(paired.key_of(&paired.active_home)?);
    let moved = take_over_when_gone(
        &paired.backup_home.data,
        &paired.backup,
        &paired.backup_home.key,
        Some(&skewed_active),
        &[],
        Some((&paired.owner, &account)),
        Duration::ZERO,
    )
    .await?;
    assert_eq!(
        moved,
        Moved::Stayed,
        "an authenticated signed refusal proves the active device is alive"
    );
    assert!(is_active(&paired.active).await && !is_active(&paired.backup).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn a_backup_refuses_peer_takeover_vote_while_active_chain_is_fresh() -> anyhow::Result<()> {
    use crate::ApprovalError;
    let paired = Paired::start().await?;
    paired.connected().await?;

    let backup_desk = HomeDesk::open(&paired.backup_home.data, &paired.backup_home.key)?
        .expect("backup home has a desk");
    backup_desk.attach(&paired.backup);
    let change = paired
        .backup
        .embedded_vera()
        .expect("backup runs embedded vera")
        .takeover_change()
        .await?;

    // A non-active sender (e.g. a second backup partitioned from the active)
    // must be refused while this backup still sees fresh blocks from active.
    let other_backup_key = "11".repeat(32);
    let refused = backup_desk
        .approve_term_from_peer(&other_backup_key, &change)
        .await;
    assert!(
        matches!(refused, Err(ApprovalError::Refused(_))),
        "backup must refuse takeover vote while active chain is fresh, got {refused:?}"
    );

    // By contrast, the current active holder initiating a planned handover
    // is not blocked by the chain-freshness guard.
    let active_key = paired.key_of(&paired.active_home)?;
    let approved = backup_desk
        .approve_term_from_peer(&active_key, &change)
        .await;
    assert!(
        approved.is_ok(),
        "active holder handover must still be approved while chain is fresh, got {approved:?}"
    );

    paired.stop().await
}

#[nuclei::test(threads = 2)]
async fn failed_handover_cleanup_keeps_proposals_paused() -> anyhow::Result<()> {
    let home = tempfile::tempdir()?;
    std::fs::write(home.path().join(super::DEPLOYMENT_RECORD), b"{")?;
    let mut resumed = false;
    let result = super::resume_unjournaled(home.path(), async {
        resumed = true;
        Ok(())
    })
    .await;
    assert!(result.is_err());
    assert!(!resumed);
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn proposals_resume_only_after_the_journaled_handover_is_gone() -> anyhow::Result<()> {
    use gents_store::local::document_acp::{recorded_deployment, PendingHandover, PendingSwitch};
    let paired = Paired::start().await?;
    let data = &paired.active_home.data;
    let holder = paired.key_of(&paired.backup_home)?;
    // A journal write can report an error after it replaced the record.
    crate::role::begin_handover(
        data,
        PendingSwitch::Backup {
            holder: holder.clone(),
            active: free_listen()?,
        },
        PendingHandover {
            holder,
            term: 1,
            certificate: serde_json::Value::Null,
        },
    )?;
    crate::role::abandon_follow(data)?;
    let record = recorded_deployment(data)?.unwrap();
    assert!(matches!(record.pending, Some(PendingSwitch::Backup { .. })));
    assert_eq!(record.pending_handover.unwrap().term, 1);
    let mut journaled = None;
    super::resume_unjournaled(data, async {
        journaled =
            Some(recorded_deployment(data)?.is_some_and(|record| {
                record.pending.is_some() || record.pending_handover.is_some()
            }));
        Ok(())
    })
    .await?;
    assert_eq!(journaled, Some(false));
    paired.stop().await
}
