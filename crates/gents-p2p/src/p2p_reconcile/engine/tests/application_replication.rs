fn carried_at(admin: &MockAdmin, address: &str) -> Option<BTreeSet<String>> {
    admin
        .replicators
        .lock()
        .unwrap()
        .get(address)
        .map(|replicator| replicator.collections.iter().cloned().collect())
}

fn collection_ids(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| mock_collection_id(name)).collect()
}

#[nuclei::test]
async fn application_replication_outlasts_route_repair_and_ends_with_the_enrollment() {
    use crate::operations::replication::{add_peer_collections, remove_peer_collections};

    let route = |collections: &[&str]| PairingDesired {
        replicator_addresses: set(&[TEST_TRANSPORT_ADDRESS_A]),
        replicator_collections: set(collections),
        ..Default::default()
    };
    let admin = MockAdmin::default();
    admin
        .active
        .lock()
        .unwrap()
        .push(TEST_TRANSPORT_PEER_ID.into());
    let store = MockStore::default();
    *store.desired.lock().unwrap() = Ok(Some(route(&["PeerRegistry"])));

    let enrolled = reconcile_peer_tick(&admin, &store, "peer-a").await.unwrap();
    assert_eq!(
        enrolled.ops_applied,
        vec![DiffOp::InstallReplicator(TEST_TRANSPORT_ADDRESS_A.into())]
    );

    let held = admin.peer_replicators.hold(TEST_TRANSPORT_PEER_ID).await;
    let added = add_peer_collections(
        &admin,
        &held,
        TEST_TRANSPORT_ADDRESS_A,
        &set(&["Note", "Recipe"]),
        &one_filter("Note", "author", "did:key:phone"),
    )
    .await
    .unwrap();
    drop(held);
    assert_eq!(added.collections, vec!["Note", "Recipe"]);
    assert_eq!(added.filtered_collections, vec!["Note"]);
    assert_eq!(added.managed_collection_count, 1);

    let quiet = reconcile_peer_tick(&admin, &store, "peer-a").await.unwrap();
    assert_eq!(quiet.ops_applied, Vec::new());
    assert!(quiet.live_route_matches);
    assert_eq!(
        carried_at(&admin, TEST_TRANSPORT_ADDRESS_A),
        Some(collection_ids(&["Note", "PeerRegistry", "Recipe"]))
    );

    *store.desired.lock().unwrap() = Ok(Some(route(&["NodeDirectoryEntry", "PeerRegistry"])));
    let repaired = reconcile_peer_tick(&admin, &store, "peer-a").await.unwrap();
    assert_eq!(
        repaired.ops_applied,
        vec![
            DiffOp::WithdrawReplicator(TEST_TRANSPORT_ADDRESS_A.into()),
            DiffOp::InstallReplicator(TEST_TRANSPORT_ADDRESS_A.into()),
        ]
    );
    assert!(repaired.live_route_matches);
    assert_eq!(
        carried_at(&admin, TEST_TRANSPORT_ADDRESS_A),
        Some(collection_ids(&[
            "NodeDirectoryEntry",
            "Note",
            "PeerRegistry",
            "Recipe"
        ]))
    );
    let live_filters = admin.replicators.lock().unwrap()[TEST_TRANSPORT_ADDRESS_A]
        .filters
        .clone()
        .unwrap();
    assert!(live_filters.contains_key(&mock_collection_id("Note")));

    let held = admin.peer_replicators.hold(TEST_TRANSPORT_PEER_ID).await;
    let removed = remove_peer_collections(&admin, &held, &set(&["Recipe"]))
        .await
        .unwrap();
    drop(held);
    assert_eq!(removed.collections, vec!["Note"]);
    assert_eq!(removed.managed_collection_count, 2);

    *store.desired.lock().unwrap() = Ok(None);
    let revoked = reconcile_peer_tick(&admin, &store, "peer-a").await.unwrap();
    assert_eq!(
        revoked.ops_applied,
        vec![DiffOp::TeardownReplicator(TEST_TRANSPORT_ADDRESS_A.into())]
    );
    assert_eq!(carried_at(&admin, TEST_TRANSPORT_ADDRESS_A), None);
    assert!(store.applied.lock().unwrap().is_empty());
}
