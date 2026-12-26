//! Who approves a switch of a shared home's active device: the two devices
//! of a handover, the account key for a device left alone, and the account
//! key in the next term when the successor approved another change.

use gents_store::local::document_acp::{recorded_deployment, DocumentAcpError};
use gents_store::test_support::found_on_node;
use vera_embedded::TermChange;

use super::{
    after_refusal, approvers, hand_over, next_account_change, take_over_alone, ApprovalScheme,
    Approvers, Next, Refusal,
};
use crate::pairing::tests::{users, Paired, POLICY};
use crate::{home_devices, remove_device};

#[test]
fn account_fallback_requires_a_strictly_later_term() {
    let change: TermChange = serde_json::from_value(serde_json::json!({
        "genesis_id": format!("0x{}", "11".repeat(32)),
        "term": 3,
        "holder": format!("0x{}", "22".repeat(32)),
        "cut": {"height": 10, "block": format!("0x{}", "33".repeat(32))},
    }))
    .unwrap();
    let approved = TermChange {
        term: u64::MAX - 1,
        ..change
    };
    let next = next_account_change(change, Some(approved)).unwrap();
    assert_eq!(next.term, u64::MAX);
    assert_eq!(next.cut, change.cut);
    assert_eq!(next.holder, change.holder);
    assert!(matches!(
        next_account_change(change, Some(next)),
        Err(DocumentAcpError::TermExhausted)
    ));
}

#[test]
fn who_approves_a_switch_matches_the_lean_model() {
    gents_lean_vocab::families::term_approval_approvers::replay::<Approvers>(|input| {
        approvers(input.another_at_hand)
    });
}

#[test]
fn what_follows_a_refused_approval_matches_the_lean_model() {
    gents_lean_vocab::families::term_approval_after_refusal::replay::<ApprovalScheme, Next, Refusal>(
        |input| after_refusal(input.approval_scheme, input.refusal, input.account_held),
    );
}

#[test]
fn next_account_term_matches_the_lean_model() {
    gents_lean_vocab::families::term_approval_next_account_term::replay(|input| {
        super::next_account_term(input.proposed, input.approved, input.max_term)
    });
}

async fn is_active(node: &defra_node::Node) -> bool {
    node.embedded_vera()
        .expect("the home runs its node")
        .is_active()
        .await
}

#[nuclei::test(threads = 4)]
async fn two_listed_devices_approve_a_handover_between_them() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    paired.connected().await?;
    let vera_embedded::TermAuthorization::Classical(certificate) = hand_over(
        &paired.active,
        &backup_key,
        &[paired
            .backup
            .embedded_vera()
            .expect("the backup runs its node") as &dyn crate::TermApprover],
        None,
    )
    .await?
    else {
        anyhow::bail!("expected a classical fixture certificate")
    };
    assert_eq!(certificate.devices.len(), 2, "{certificate:?}");
    assert!(certificate.approvals.is_empty(), "no account approval");
    assert_eq!(certificate.change.term, 1);

    paired
        .backup
        .take_over_embedded_vera(certificate.clone())
        .await?;
    let discarded = paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .follow(certificate)
        .await?;
    assert!(discarded.is_empty(), "a handover voids nothing");
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn the_last_device_takes_over_with_the_account_key_and_removes_the_lost_one(
) -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let active_key = paired.key_of(&paired.active_home)?;
    let departed = identity::Did::new(paired.active_home.identity.did())?;
    let departed_scope = recorded_deployment(&paired.active_home.data)?
        .and_then(|deployment| deployment.transport)
        .expect("the original active device has an account scope");
    use super::super::device_state::tests::transport_grants;
    assert_eq!(
        transport_grants(&paired.active, &departed_scope, &departed).await?,
        [true; 4]
    );
    paired.active.shutdown().await?;

    let certificate = take_over_alone(&paired.backup, (&paired.owner, &account)).await?;
    assert!(certificate.devices.is_empty(), "no device approval");
    assert_eq!(certificate.approvals.len(), 1, "{certificate:?}");
    super::super::switch::take_over(&paired.backup_home.data, &paired.backup, certificate).await?;
    assert!(is_active(&paired.backup).await);

    remove_device(
        &paired.backup_home.data,
        &paired.backup,
        &paired.owner,
        &active_key,
    )
    .await?;
    assert_eq!(
        transport_grants(&paired.backup, &departed_scope, &departed).await?,
        [false; 4]
    );
    let listed = home_devices(&paired.backup_home.data, &paired.backup).await?;
    assert!(
        listed.iter().all(|device| device.key != active_key),
        "{listed:?}"
    );
    let removed = <[u8; 32]>::try_from(hex::decode(&active_key)?).expect("32 bytes");
    let state = paired
        .backup
        .embedded_vera()
        .expect("the home runs its node")
        .devices()
        .await?;
    assert!(state
        .get(&removed)
        .is_some_and(|entry| entry.removed.is_some()));
    paired.backup.shutdown().await?;
    drop(paired.backup);
    let (reopened, _) = paired.backup_home.serve().await?;
    assert!(is_active(&reopened).await);
    assert_eq!(
        transport_grants(&reopened, &departed_scope, &departed).await?,
        [false; 4]
    );
    let state = reopened
        .embedded_vera()
        .expect("the home runs its node")
        .devices()
        .await?;
    assert!(state
        .get(&removed)
        .is_some_and(|entry| entry.removed.is_some()));
    reopened.shutdown().await?;
    Ok(())
}

/// The successor approves its own take-over for term 1 at its newest block,
/// as an attempt that never certified leaves it, and the active device
/// finalizes a block above it, so a handover names another change.
async fn approved_elsewhere(paired: &Paired, scheme: ApprovalScheme) -> anyhow::Result<TermChange> {
    let backup = paired
        .backup
        .embedded_vera()
        .expect("the backup runs its node");
    let other = backup.takeover_change().await?;
    match scheme {
        ApprovalScheme::Hybrid => {
            crate::TermApprover::approve_hybrid_term(backup, &other).await?;
        }
        ApprovalScheme::Classical => {
            backup.approve_term(&other).await?;
        }
        ApprovalScheme::Refuse => anyhow::bail!("fixture must approve a term"),
    }
    let owner = paired
        .active
        .vera_acp()
        .expect("access control")
        .self_did()
        .expect("actor")
        .to_owned();
    let policy = paired
        .active
        .vera_acp()
        .expect("access control")
        .add_policy(&owner, POLICY, None)
        .await
        .map_err(anyhow::Error::msg)?;
    found_on_node(
        &paired.backup,
        "the backup holds the later block",
        async || paired.backup.add_collection(&users(&policy)).await.ok(),
    )
    .await;
    Ok(other)
}

#[nuclei::test(threads = 4)]
async fn a_successor_that_approved_another_change_is_moved_to_the_next_term_by_the_account(
) -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    let other = approved_elsewhere(&paired, ApprovalScheme::Classical).await?;

    paired.connected().await?;
    let vera_embedded::TermAuthorization::Classical(certificate) = hand_over(
        &paired.active,
        &backup_key,
        &[paired
            .backup
            .embedded_vera()
            .expect("the backup runs its node") as &dyn crate::TermApprover],
        Some((&paired.owner, &account)),
    )
    .await?
    else {
        anyhow::bail!("expected a classical fixture certificate")
    };
    assert_eq!(certificate.change.term, other.term + 1, "{certificate:?}");
    assert_eq!(certificate.approvals.len(), 1, "the account approves it");
    paired
        .backup
        .take_over_embedded_vera(certificate.clone())
        .await?;
    paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .follow(certificate)
        .await?;
    assert!(is_active(&paired.backup).await && !is_active(&paired.active).await);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn a_failed_account_fallback_resumes_proposals() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let wrong_account = identity::Did::new(paired.backup_home.identity.did())?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    approved_elsewhere(&paired, ApprovalScheme::Classical).await?;
    paired.connected().await?;
    let refused = hand_over(
        &paired.active,
        &backup_key,
        &[paired.backup.embedded_vera().expect("backup Vera") as &dyn crate::TermApprover],
        Some((&paired.owner, &wrong_account)),
    )
    .await;
    assert!(matches!(refused, Err(DocumentAcpError::NotMoved(_))));
    assert!(is_active(&paired.active).await);
    assert_proposals_resumed(&paired).await?;
    paired.stop().await
}

async fn assert_proposals_resumed(paired: &Paired) -> anyhow::Result<()> {
    let acp = paired.active.vera_acp().expect("access control");
    let owner = acp.self_did().expect("actor").to_owned();
    acp.add_policy(&owner, POLICY, None)
        .await
        .map_err(anyhow::Error::msg)?;
    Ok(())
}

#[nuclei::test(threads = 4)]
async fn a_refused_hybrid_handover_does_not_escalate_to_the_account() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    paired.enroll_transport().await?;
    let paired = paired.restart(false).await?;
    let account = paired.account()?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    approved_elsewhere(&paired, ApprovalScheme::Hybrid).await?;
    paired.connected().await?;
    let refused = hand_over(
        &paired.active,
        &backup_key,
        &[paired.backup.embedded_vera().expect("backup Vera") as &dyn crate::TermApprover],
        Some((&paired.owner, &account)),
    )
    .await;
    let Err(DocumentAcpError::NotMoved(source)) = refused else {
        anyhow::bail!("expected a refused hybrid handover: {refused:?}");
    };
    assert!(
        matches!(
            source.downcast_ref::<crate::ApprovalError>(),
            Some(crate::ApprovalError::ApprovedOther(_))
        ),
        "{source:?}"
    );
    assert!(is_active(&paired.active).await);
    assert_proposals_resumed(&paired).await?;
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn without_the_account_a_refused_handover_leaves_the_home_where_it_was() -> anyhow::Result<()>
{
    let paired = Paired::start().await?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    approved_elsewhere(&paired, ApprovalScheme::Classical).await?;

    paired.connected().await?;
    let refused = hand_over(
        &paired.active,
        &backup_key,
        &[paired
            .backup
            .embedded_vera()
            .expect("the backup runs its node") as &dyn crate::TermApprover],
        None,
    )
    .await;
    assert!(
        matches!(refused, Err(DocumentAcpError::NotMoved(_))),
        "a refused handover moved the home: {refused:?}"
    );
    assert!(is_active(&paired.active).await);
    assert_proposals_resumed(&paired).await?;
    paired.stop().await
}

#[test]
fn the_majority_requirement_matches_the_lean_model() {
    gents_lean_vocab::families::term_approval_enough_approvals::replay(|input| {
        super::enough_approvals(input.required as usize, input.received as usize)
    });
}
