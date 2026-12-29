//! The account lists and removes a shared home's devices in the
//! deployment's state, once however often a change is sent, and the home's
//! devices are the stored ones the state counts.

use gents_store::local::document_acp::administration::{
    administer_outcome, after_administer, AdministerNext, AdministerOutcome,
};
use gents_store::local::document_acp::embedded_vera::device_key;
use gents_store::local::document_acp::recorded_deployment;
use gents_store::schema::catalog::SharedTransportHome;
use vera_embedded::{DeviceChange, DeviceKey, HostError};

use super::{administer, approved, counts, removes_earlier, Earlier, StateRecord};
use crate::devices::DeviceList;
use crate::pairing::tests::{request, Paired};
use crate::test_support::shared_home::free_listen;
use crate::{change_device, home_devices, pair_device, recorded_devices, remove_device, HomeDesk};

#[test]
fn interrupted_pairing_recovery_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_withdraw_interrupted_pairing::replay(|input| {
        super::withdraw_interrupted_pairing(input.voter_certified)
    });
}

#[test]
fn interrupted_pairing_grant_recovery_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_settle_interrupted_grant::replay::<
        super::GrantCleanup,
        super::PairingGrant,
    >(|input| super::settle_interrupted_grant(input.pairing_grant));
}

#[test]
fn which_devices_count_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_counts::replay::<StateRecord>(|input| {
        counts(input.state_record)
    });
}

#[test]
fn what_follows_an_administrative_request_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_after_administer::replay::<
        AdministerNext,
        AdministerOutcome,
    >(|input| after_administer(input.administer_outcome, input.expired));
}

#[test]
fn which_earlier_key_goes_matches_the_lean_model() {
    gents_lean_vocab::families::device_list_removes_earlier::replay::<Earlier>(|input| {
        removes_earlier(input.earlier, input.listed)
    });
}

#[test]
fn a_nodes_answer_is_read_as_what_the_request_may_have_done() {
    for (answer, outcome) in [
        (Ok(()), AdministerOutcome::Applied),
        (
            Err(HostError::AdministrationRefused("sequence".into())),
            AdministerOutcome::Refused,
        ),
        (
            Err(HostError::Administration("no receipt".into())),
            AdministerOutcome::Unanswered,
        ),
        (Err(HostError::NotRunning), AdministerOutcome::Stopped),
    ] {
        assert_eq!(
            administer_outcome(&answer.map_err(vera_embedded::Error::Host)),
            outcome
        );
    }
}

fn listed(state: &vera_embedded::DeviceSet, key: &vera_embedded::PublicKey) -> usize {
    let key = <[u8; 32]>::try_from(key.as_ref()).expect("32 bytes");
    state.listed().filter(|device| *device == key).count()
}

#[nuclei::test(threads = 4)]
async fn a_saved_peer_address_is_ignored_after_its_vera_key_is_revoked() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let data = &paired.active_home.data;
    let backup_key = paired.key_of(&paired.backup_home)?;
    let book = DeviceList::of(data);
    book.remember_peer_address(
        paired.backup_home.identity.did(),
        "backup-address".to_owned(),
    )?;
    let desk = HomeDesk::open(data, &paired.active_home.key)?.expect("a shared home");
    desk.attach(&paired.active);
    let peers = desk.listed_peers_with_addresses().await?;
    assert!(matches!(peers.as_slice(), [peer] if peer.key == backup_key));

    change_device(
        data,
        &paired.active,
        &paired.owner,
        DeviceChange::Remove(device_key(&backup_key)?),
    )
    .await?;
    assert!(book
        .read()?
        .iter()
        .any(|device| device.key == backup_key && device.peer_address.is_some()));
    assert!(desk.listed_peers_with_addresses().await?.is_empty());
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn the_account_lists_and_removes_a_device_once_however_often_it_is_sent() -> anyhow::Result<()>
{
    let paired = Paired::start().await?;
    let account = paired.account()?;
    let hosted = paired
        .active
        .embedded_vera()
        .expect("the home runs its node");
    let backup_key = paired.key_of(&paired.backup_home)?;
    let backup = device_key(&backup_key)?;
    assert_eq!(
        listed(&hosted.devices().await?, &backup),
        1,
        "the pairing lists it"
    );
    change_device(
        &paired.active_home.data,
        &paired.active,
        &paired.owner,
        DeviceChange::Add(backup.clone()),
    )
    .await?;
    assert_eq!(listed(&hosted.devices().await?, &backup), 1);

    let another = DeviceKey::generate()?.public_key();
    let request = hosted
        .device_request(DeviceChange::Add(another.clone()), super::now() + 300)
        .await?;
    let signed = approved(&paired.owner, &account, request).await?;
    for send in ["first", "again"] {
        administer(hosted, &signed)
            .await
            .unwrap_or_else(|unsettled| panic!("{send}: {:?}", unsettled.error));
        assert_eq!(listed(&hosted.devices().await?, &another), 1, "{send}");
    }

    let data = &paired.active_home.data;
    let book = DeviceList::of(data);
    let original = book
        .read()?
        .into_iter()
        .find(|device| device.key == backup_key)
        .unwrap();
    let mut relayed = original.clone();
    relayed.node.clear();
    book.restore(&backup_key, Some(relayed))?;
    assert!(matches!(
        remove_device(data, &paired.active, &paired.owner, &backup_key).await,
        Err(super::DocumentAcpError::DevicesDamaged)
    ));
    assert_eq!(listed(&hosted.devices().await?, &backup), 1);
    book.restore(&backup_key, Some(original))?;

    for removal in ["first", "again"] {
        remove_device(
            &paired.active_home.data,
            &paired.active,
            &paired.owner,
            &backup_key,
        )
        .await?;
        assert_eq!(listed(&hosted.devices().await?, &backup), 0, "{removal}");
        for devices in [
            recorded_devices(&paired.active_home.data)?,
            home_devices(&paired.active_home.data, &paired.active).await?,
        ] {
            assert!(
                devices.iter().all(|device| device.key != backup_key),
                "{removal}: {devices:?}"
            );
        }
    }
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn a_device_the_state_removed_does_not_count_though_the_home_stores_it() -> anyhow::Result<()>
{
    let paired = Paired::start().await?;
    let backup_key = paired.key_of(&paired.backup_home)?;
    let backup = identity::Did::new(paired.backup_home.identity.did())?;
    let scope = recorded_deployment(&paired.backup_home.data)?
        .and_then(|deployment| deployment.transport)
        .expect("the paired home has an account scope");
    change_device(
        &paired.active_home.data,
        &paired.active,
        &paired.owner,
        DeviceChange::Remove(device_key(&backup_key)?),
    )
    .await?;
    assert!(recorded_devices(&paired.active_home.data)?
        .iter()
        .any(|device| device.key == backup_key));
    let counted = home_devices(&paired.active_home.data, &paired.active).await?;
    assert_eq!(counted.len(), 1, "{counted:?}");
    assert!(counted.iter().all(|device| device.key != backup_key));
    assert_eq!(
        transport_grants(&paired.active, &scope, &backup).await?,
        [true; 4]
    );
    remove_device(
        &paired.active_home.data,
        &paired.active,
        &paired.owner,
        &backup_key,
    )
    .await?;
    assert_eq!(
        transport_grants(&paired.active, &scope, &backup).await?,
        [false; 4]
    );
    assert!(!recorded_devices(&paired.active_home.data)?
        .iter()
        .any(|device| device.key == backup_key));
    paired.stop().await
}

pub(crate) async fn transport_grants(
    node: &defra_node::Node,
    scope: &SharedTransportHome,
    device: &identity::Did,
) -> anyhow::Result<[bool; 4]> {
    use acp::ActorRelationshipObservation;
    use gents_protocol::schemas::{BuiltInPolicy, HomePolicyIds};

    let provider = node.document_acp();
    let policy = HomePolicyIds::embedded_vera_transport_v2().id(BuiltInPolicy::Household);
    let mut observed = [false; 4];
    for (result, (resource, document, relation)) in observed.iter_mut().zip([
        ("device_groups", scope.group.as_str(), "member"),
        ("nodes", scope.device_node.as_str(), "runtime_reader"),
        ("nodes", scope.device_node.as_str(), "transport_publisher"),
        ("nodes", scope.device_node.as_str(), "tenant_creator"),
    ]) {
        *result = provider
            .observe_actor_relationship(ActorRelationshipObservation {
                requester: &scope.account,
                target: device,
                policy,
                resource,
                document,
                relation,
            })
            .await?;
    }
    Ok(observed)
}

#[nuclei::test(threads = 4)]
async fn pairing_a_device_again_removes_the_key_it_was_listed_under() -> anyhow::Result<()> {
    let paired = Paired::start().await?;
    let earlier = paired.key_of(&paired.backup_home)?;
    let joining = request(paired.backup_home.identity.did(), Some(free_listen()?));
    let pairing = pair_device(
        &paired.active_home.data,
        &paired.active,
        &paired.owner,
        &joining,
    )
    .await?;
    let key = pairing.device_key();
    assert_ne!(key, earlier);

    let state = paired
        .active
        .embedded_vera()
        .expect("the home runs its node")
        .devices()
        .await?;
    assert_eq!(listed(&state, &device_key(&key)?), 1);
    let earlier_bytes = <[u8; 32]>::try_from(hex::decode(&earlier)?).expect("32 bytes");
    assert!(
        state
            .get(&earlier_bytes)
            .is_some_and(|entry| entry.removed.is_some()),
        "the earlier key is removed from the state"
    );
    let stored = recorded_devices(&paired.active_home.data)?;
    let entry = stored
        .iter()
        .find(|device| device.node == paired.backup_home.identity.did())
        .expect("the device is stored");
    assert_eq!(entry.key, key);
    assert_eq!(entry.replaced, std::slice::from_ref(&earlier));
    drop(pairing);
    let data = &paired.active_home.data;
    assert!(super::pending_pairing_grant(data, &earlier)
        .await?
        .is_some());
    remove_device(data, &paired.active, &paired.owner, &key).await?;
    assert!(super::pending_pairing_grant(data, &earlier)
        .await?
        .is_none());
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn an_interrupted_pairing_without_its_key_preserves_a_later_acp_admission(
) -> anyhow::Result<()> {
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    let scope = recorded_deployment(data)?
        .and_then(|deployment| deployment.transport)
        .unwrap();
    paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await?;
    let expected = DeviceKey::generate()?.public_key();
    super::withdraw_unenrolled_device(
        data,
        &paired.active,
        &paired.owner,
        &account,
        &candidate,
        &hex::encode(expected.as_ref()),
    )
    .await?;
    assert!(
        paired
            .owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", &candidate)
            .await?
    );
    // The earlier pairing can also have removed its Vera key, cleared its
    // local entry, and stopped before deleting its pending journal. A later
    // independent grant still belongs to the account, not that old key.
    change_device(
        data,
        &paired.active,
        &paired.owner,
        DeviceChange::Add(expected.clone()),
    )
    .await?;
    change_device(
        data,
        &paired.active,
        &paired.owner,
        DeviceChange::Remove(expected.clone()),
    )
    .await?;
    paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, false)
        .await?;
    paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await?;
    super::withdraw_unenrolled_device(
        data,
        &paired.active,
        &paired.owner,
        &account,
        &candidate,
        &hex::encode(expected.as_ref()),
    )
    .await?;
    assert!(
        paired
            .owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", &candidate)
            .await?
    );
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn interrupted_pairing_with_an_orphaned_vera_key_reclaims_the_slot() -> anyhow::Result<()> {
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    let expected = DeviceKey::generate()?.public_key();
    let scope = recorded_deployment(data)?
        .and_then(|deployment| deployment.transport)
        .unwrap();
    paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await?;
    change_device(
        data,
        &paired.active,
        &paired.owner,
        DeviceChange::Add(expected.clone()),
    )
    .await?;
    let hosted = paired.active.embedded_vera().unwrap();
    assert_eq!(listed(&hosted.devices().await?, &expected), 1);
    super::withdraw_unenrolled_device(
        data,
        &paired.active,
        &paired.owner,
        &account,
        &candidate,
        &hex::encode(expected.as_ref()),
    )
    .await?;
    assert_eq!(listed(&hosted.devices().await?, &expected), 0);
    assert!(
        paired
            .owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", &candidate)
            .await?
    );
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn enrollment_finality_consumes_the_sequence_of_a_prepared_withdrawal() -> anyhow::Result<()>
{
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let key = paired.key_of(&paired.backup_home)?;
    let candidate = identity::Did::new(paired.backup_home.identity.did())?;
    let hosted = paired.active.embedded_vera().unwrap();
    let device = super::key_bytes(&device_key(&key)?)?;
    let removal = super::withdrawal_request(hosted, device)
        .await?
        .expect("the backup has not enrolled");
    let signed = approved(&paired.owner, &account, removal).await?;
    paired
        .enrolls_backup(&paired.backup_home, &paired.backup)
        .await?;
    let refused = administer(hosted, &signed).await.unwrap_err();
    assert_eq!(refused.next, AdministerNext::Withdraw);
    assert!(super::withdrawal_request(hosted, device).await?.is_none());
    super::withdraw_unenrolled_device(
        data,
        &paired.active,
        &paired.owner,
        &account,
        &candidate,
        &key,
    )
    .await?;
    assert_eq!(listed(&hosted.devices().await?, &device_key(&key)?), 1);
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn interrupted_pairing_resolves_an_add_before_reclaiming_the_key() -> anyhow::Result<()> {
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    let expected = DeviceKey::generate()?.public_key();
    let hosted = paired.active.embedded_vera().unwrap();
    let request = hosted
        .device_request(DeviceChange::Add(expected.clone()), super::now() + 300)
        .await?;
    let signed = approved(&paired.owner, &account, request).await?;
    gents_store::local::document_acp::update_deployment(data, |deployment| {
        deployment.pending_device_add = Some(serde_json::to_value(&signed).unwrap());
        Ok(Some(()))
    })?;
    assert_eq!(listed(&hosted.devices().await?, &expected), 0);
    super::withdraw_unenrolled_device(
        data,
        &paired.active,
        &paired.owner,
        &account,
        &candidate,
        &hex::encode(expected.as_ref()),
    )
    .await?;
    let state = hosted.devices().await?;
    assert_eq!(
        super::record_of(Some(&state), &super::key_bytes(&expected)?),
        StateRecord::Removed
    );
    assert!(recorded_deployment(data)?
        .unwrap()
        .pending_device_add
        .is_none());
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn interrupted_pairing_removes_attempt_before_node_creation() -> anyhow::Result<()> {
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let group = recorded_deployment(data)?.unwrap().transport.unwrap().group;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    for member in [false, true] {
        if member {
            paired
                .owner
                .add_actor_relationship("AccountDeviceGroup", &group, "member", &candidate)
                .await?;
        }
        let key = hex::encode(DeviceKey::generate()?.public_key().as_ref());
        let intent = super::PendingPairingGrant {
            operation: rand::random(),
            key: key.clone(),
            candidate: candidate.clone(),
            group: group.clone(),
            standing: super::PairingGrant::Attempted,
        };
        super::record_pairing_grant(data, intent).await?;
        remove_device(data, &paired.active, &paired.owner, &key).await?;
        assert!(super::pending_pairing_grant(data, &key).await?.is_none());
        assert_eq!(
            paired
                .owner
                .holds_shared_device_membership(&group, &candidate)
                .await?,
            Some(false)
        );
    }
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn interrupted_pairing_retains_ambiguous_grant_and_preexisting_relations(
) -> anyhow::Result<()> {
    use gents_store::local::document_acp::{Deployment, DocumentAcpError, PendingPairingGrant};
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    let device = DeviceKey::generate()?.public_key();
    let key = hex::encode(device.as_ref());
    let deployment = recorded_deployment(data)?.unwrap();
    let scope = deployment.transport.clone().unwrap();
    let mut previous_record = serde_json::to_value(deployment)?;
    previous_record
        .as_object_mut()
        .unwrap()
        .remove("pending_pairing_grants");
    assert!(serde_json::from_value::<Deployment>(previous_record)?
        .pending_pairing_grants
        .is_empty());
    let document = paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await?;
    paired
        .owner
        .delete_actor_relationship("AccountDeviceGroup", &scope.group, "member", &candidate)
        .await?;
    let intent = PendingPairingGrant {
        operation: rand::random(),
        key: key.clone(),
        candidate: candidate.clone(),
        group: scope.group.clone(),
        standing: super::PairingGrant::Attempted,
    };
    let mut previous = intent.clone();
    previous.operation[0] ^= 1;
    super::record_pairing_grant(data, previous.clone()).await?;
    super::clear_pairing_grant(data, &key).await?;
    super::record_pairing_grant(data, intent.clone()).await?;
    assert!(matches!(
        super::confirm_pairing_grant(data, &key, previous.operation).await,
        Err(DocumentAcpError::PairingGrantOwnershipUnknown)
    ));
    assert_eq!(
        super::pending_pairing_grant(data, &key).await?,
        Some(intent.clone())
    );
    paired
        .owner
        .set_shared_device_membership(&scope.group, &candidate, true)
        .await?;
    change_device(
        data,
        &paired.active,
        &paired.owner,
        DeviceChange::Add(device.clone()),
    )
    .await?;
    let hosted = paired.active.embedded_vera().unwrap();
    for _ in 0..2 {
        let outcome = super::withdraw_unenrolled_device(
            data,
            &paired.active,
            &paired.owner,
            &account,
            &candidate,
            &key,
        )
        .await;
        assert!(matches!(
            outcome,
            Err(DocumentAcpError::PairingGrantOwnershipUnknown)
        ));
        assert_eq!(
            super::record_of(Some(&hosted.devices().await?), &super::key_bytes(&device)?),
            StateRecord::Removed
        );
        assert_eq!(
            super::pending_pairing_grant(data, &key).await?,
            Some(intent.clone())
        );
        assert!(
            paired
                .owner
                .observe_actor_relationship(
                    "AccountDeviceGroup",
                    &scope.group,
                    "member",
                    &candidate
                )
                .await?
        );
        for relation in super::DEVICE_NODE_RELATIONS {
            assert!(
                paired
                    .owner
                    .observe_actor_relationship("Node", &document, relation, &candidate)
                    .await?
            );
        }
    }
    remove_device(data, &paired.active, &paired.owner, &key).await?;
    assert!(super::pending_pairing_grant(data, &key).await?.is_none());
    for relation in super::DEVICE_NODE_RELATIONS {
        assert!(
            !paired
                .owner
                .observe_actor_relationship("Node", &document, relation, &candidate)
                .await?
        );
    }
    assert!(
        !paired
            .owner
            .observe_actor_relationship("AccountDeviceGroup", &scope.group, "member", &candidate)
            .await?
    );
    paired.stop().await
}

#[nuclei::test(threads = 4)]
async fn interrupted_pairing_revokes_only_the_grant_it_wrote() -> anyhow::Result<()> {
    let paired = Paired::start_unenrolled().await?;
    let data = &paired.active_home.data;
    let account = paired.account()?;
    let candidate = identity::Did::new("did:key:z6MkfXG2FkNy3u7Eg3jm8e2YQpGz7Z1JqWgHDAP1hLk9r2bR")?;
    let group = recorded_deployment(data)?
        .and_then(|deployment| deployment.transport)
        .unwrap()
        .group;
    for (held_before, standing) in [
        (false, super::PairingGrant::Granted),
        (false, super::PairingGrant::Granted),
        (true, super::PairingGrant::Held),
    ] {
        if held_before {
            paired
                .owner
                .set_shared_device_membership(&group, &candidate, true)
                .await?;
        }
        let device = DeviceKey::generate()?.public_key();
        let key = hex::encode(device.as_ref());
        change_device(
            data,
            &paired.active,
            &paired.owner,
            DeviceChange::Add(device.clone()),
        )
        .await?;
        super::grant_pairing_membership(data, &paired.owner, &key, &candidate, &group).await?;
        assert_eq!(
            super::pending_pairing_grant(data, &key)
                .await?
                .map(|grant| grant.standing),
            Some(standing)
        );
        super::withdraw_unenrolled_device(
            data,
            &paired.active,
            &paired.owner,
            &account,
            &candidate,
            &key,
        )
        .await?;
        let state = paired.active.embedded_vera().unwrap().devices().await?;
        assert_eq!(listed(&state, &device), 0);
        assert!(super::pending_pairing_grant(data, &key).await?.is_none());
        assert_eq!(
            paired
                .owner
                .holds_shared_device_membership(&group, &candidate)
                .await?,
            Some(held_before)
        );
    }
    paired.stop().await
}
