#[nuclei::test]
async fn pairing_sweep_races_shutdown_as_the_lean_supervisor_model() {
    for case in gents_lean_vocab::families::pairing_reconcile_supervisor_shutdown_race::cases() {
        let store = MockStore::with_desired(Some(PairingDesired {
            replicator_addresses: set(&[TEST_TRANSPORT_ADDRESS_A]),
            ..Default::default()
        }));
        let started = Arc::new(nuclei::sync::Notify::new());
        let release = Arc::new(nuclei::sync::Notify::new());
        let admin = MockAdmin {
            active_peers_started: Some(started.clone()),
            active_peers_release: Some(release.clone()),
            ..Default::default()
        };
        let cancel = CancellationToken::new();
        let mut replay_connections = BTreeMap::new();
        let mut failing_peers = BTreeSet::new();
        let mut dropped = BTreeSet::new();
        let sweep = sweep_pairings_logged_until_cancelled(
            &admin,
            &store,
            &mut replay_connections,
            &mut failing_peers,
            &mut dropped,
            &cancel,
        );
        let mut sweep = std::pin::pin!(sweep);

        nuclei::select! {
            _ = started.notified() => {}
            result = &mut sweep => panic!("{}: sweep returned before admin barrier: {result:?}", case.input.name),
        }

        if case.input.cancelled_during_admin_wait {
            cancel.cancel();
        }
        let before_release = nuclei::time::timeout(Duration::from_millis(100), &mut sweep).await;
        let resolved_inside = before_release.is_ok();
        let completed = match before_release {
            Ok(completed) => Some(completed),
            Err(_) => {
                release.notify_one();
                nuclei::time::timeout(Duration::from_millis(100), &mut sweep)
                    .await
                    .ok()
            }
        };
        case.check(gents_lean_vocab::families::pairing_reconcile_supervisor_shutdown_race::ShutdownOutput {
            per_admin_call_timeout_ms: crate::p2p_reconcile::embedded_impl::DEFAULT_EMBEDDED_ADMIN_TIMEOUT
                .as_millis() as u64,
            cancellation_observed_inside_sweep: resolved_inside,
            current_admin_future_dropped: resolved_inside,
            remaining_peers_skipped: completed == Some(false),
            shutdown_join_bounded: completed.is_some(),
        });
    }
}

#[nuclei::test(start_paused = true)]
async fn pairing_reconciler_retries_sweeps_as_the_lean_supervisor_model() {
    for case in gents_lean_vocab::families::pairing_reconcile_supervisor_sweep_retry::cases() {
        let enumeration_started = Arc::new(nuclei::sync::Notify::new());
        let enumeration_release = Arc::new(nuclei::sync::Notify::new());
        let convergence_completed = Arc::new(nuclei::sync::Notify::new());
        let store = MockStore {
            desired: Mutex::new(Ok(Some(PairingDesired {
                replicator_addresses: set(&["addr1"]),
                ..Default::default()
            }))),
            list_peer_ids_failures: Mutex::new(case.input.initial_failures as usize),
            list_peer_ids_retry_started: Some(enumeration_started.clone()),
            list_peer_ids_retry_release: Some(enumeration_release.clone()),
            persist_applied_completed: Some(convergence_completed.clone()),
            ..Default::default()
        };
        let admin = MockAdmin::default();
        let event_bus = events::ChannelBus::new();
        let subscription = event_bus.subscribe_collection_changes(Vec::new()).into();
        let cancel = CancellationToken::new();
        let connections = event_bus.subscribe(&[events::EventName::PeerConnection]);
        let reconciler =
            run_pairing_reconciler_loop(
                &admin,
                &store,
                subscription,
                connections,
                crate::p2p_reconcile::intervals::DEFAULT_SWEEP,
                &cancel,
            );
        let mut reconciler = std::pin::pin!(reconciler);
        let started_at = nuclei::time::Instant::now();

        let terminated_before_enumeration = nuclei::time::timeout(Duration::from_secs(1), async {
            nuclei::select! {
                _ = enumeration_started.notified() => false,
                _ = &mut reconciler => true,
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{}: the enumeration never succeeded", case.input.name));
        let attempts = *store.list_peer_ids_calls.lock().unwrap() as u64;
        let retry_trigger = (attempts > 1).then(|| {
            if nuclei::time::Instant::now() == started_at {
                "immediateFirstIntervalTick".to_string()
            } else {
                "laterIntervalTick".to_string()
            }
        });
        let emitted_before_convergence = admin.emitted.lock().unwrap().clone();

        let converged = convergence_completed.notified();
        let mut converged = std::pin::pin!(converged);
        enumeration_release.notify_one();
        let terminated_before_convergence = nuclei::time::timeout(Duration::from_secs(1), async {
            nuclei::select! {
                _ = &mut converged => false,
                _ = &mut reconciler => true,
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{}: the sweep never converged", case.input.name));
        let converged_ops = admin.emitted.lock().unwrap().clone();
        assert!(emitted_before_convergence.is_empty(), "{}", case.input.name);
        assert_eq!(
            converged_ops,
            vec![DiffOp::InstallReplicator("addr1".to_string())],
            "{}",
            case.input.name
        );

        cancel.cancel();
        let cancellation_prioritized = nuclei::time::timeout(Duration::from_millis(100), &mut reconciler)
            .await
            .is_ok();
        case.check(
            gents_lean_vocab::families::pairing_reconcile_supervisor_sweep_retry::RetryOutput {
                failure_terminal: terminated_before_enumeration || terminated_before_convergence,
                retry_trigger,
                cancellation_prioritized,
                convergence_retried: attempts > 1,
                enumeration_attempts: attempts,
            },
        );
    }
}

#[nuclei::test]
async fn stale_peer_dial_does_not_head_of_line_block_ready_peer() {
    for case in gents_lean_vocab::families::pairing_sweep_scheduling_sweep::cases() {
        assert_eq!(
            (case.input.stalled_peers, case.input.ready_peers),
            (1, 1),
            "the mock admin stalls one dial beside one ready peer"
        );
        let desired_for = |address: &str| PairingDesired {
            replicator_addresses: set(&[address]),
            replicator_collections: set(&["AgentRequest"]),
            template_ids: set(&["conversation"]),
            ..Default::default()
        };
        let store = MultiPeerStore {
            desired: BTreeMap::from([
                ("peer-a-stale".into(), desired_for("stale-addr")),
                ("peer-z-ready".into(), desired_for("ready-addr")),
            ]),
            applied: Mutex::new(BTreeMap::new()),
        };
        let stale_started = Arc::new(nuclei::sync::Notify::new());
        let stale_release = Arc::new(nuclei::sync::Notify::new());
        let replicator_installed = Arc::new(nuclei::sync::Notify::new());
        let admin = MockAdmin {
            blocked_connect_address: Some("stale-addr".into()),
            blocked_connect_started: Some(stale_started.clone()),
            blocked_connect_release: Some(stale_release.clone()),
            replicator_installed: Some(replicator_installed.clone()),
            ..Default::default()
        };
        let mut replay_connections = BTreeMap::new();
        let mut failing_peers = BTreeSet::new();
        let sweep = sweep_pairings(&admin, &store, &mut replay_connections, &mut failing_peers);
        let mut sweep = std::pin::pin!(sweep);

        nuclei::select! {
            _ = stale_started.notified() => {}
            result = &mut sweep => panic!("sweep returned before stale dial barrier: {result:?}"),
        }
        let ready_installed =
            nuclei::time::timeout(Duration::from_millis(500), replicator_installed.notified())
                .await
                .is_ok()
                && admin.replicators.lock().unwrap().contains_key("ready-addr");

        stale_release.notify_one();
        nuclei::time::timeout(Duration::from_secs(1), &mut sweep)
            .await
            .expect("sweep must finish after stale dial is released")
            .expect("sweep result");
        let reconciled = ["stale-addr", "ready-addr"]
            .iter()
            .filter(|address| admin.replicators.lock().unwrap().contains_key(**address))
            .count();
        case.check(
            gents_lean_vocab::families::pairing_sweep_scheduling_sweep::SweepObservation {
                max_concurrent_peer_preparations: MAX_CONCURRENT_PEER_PREPARATIONS as u64,
                ready_peer_blocked: !ready_installed,
                reconciled_peers: reconciled as u64,
            },
        );
    }
}

#[nuclei::test]
async fn sweep_deduplicates_snapshot_active_peers_and_list_replicators_in_steady_state() {
    let peer_id_1 = "6fe391e1c69d66de633034ca40cda6d39ca1a3c94792f2f510add7d1421ea7b1";
    let peer_id_2 = "6fe391e1c69d66de633034ca40cda6d39ca1a3c94792f2f510add7d1421ea7b2";
    let peer_id_3 = "6fe391e1c69d66de633034ca40cda6d39ca1a3c94792f2f510add7d1421ea7b3";
    let addr_1 = format!("{peer_id_1}@127.0.0.1:56101");
    let addr_2 = format!("{peer_id_2}@127.0.0.1:56102");
    let addr_3 = format!("{peer_id_3}@127.0.0.1:56103");

    let desired_for = |addr: &str| PairingDesired {
        replicator_addresses: set(&[addr]),
        replicator_collections: set(&["AgentRequest"]),
        template_ids: set(&["conversation"]),
        ..Default::default()
    };
    let applied_for = |addr: &str| PairingApplied {
        replicator_addresses: set(&[addr]),
        ..Default::default()
    };
    let store = CountingScopedStore {
        desired: Mutex::new(BTreeMap::from([
            ("peer-1".into(), desired_for(&addr_1)),
            ("peer-2".into(), desired_for(&addr_2)),
            ("peer-3".into(), desired_for(&addr_3)),
        ])),
        applied: Mutex::new(BTreeMap::from([
            ("peer-1".into(), applied_for(&addr_1)),
            ("peer-2".into(), applied_for(&addr_2)),
            ("peer-3".into(), applied_for(&addr_3)),
        ])),
        ..Default::default()
    };

    let mut admin = MockAdmin {
        active: Mutex::new(vec![
            peer_id_1.into(),
            peer_id_2.into(),
            peer_id_3.into(),
        ]),
        ..Default::default()
    };
    for (idx, addr) in [&addr_1, &addr_2, &addr_3].iter().enumerate() {
        admin.replicators.lock().unwrap().insert(
            (*addr).clone(),
            RemoteReplicator {
                id: Some(format!("rep-{idx}")),
                collections: vec![mock_collection_id("AgentRequest")],
                address: Some((*addr).clone()),
                filters: Some(Default::default()),
            },
        );
    }

    let mut replay_connections = BTreeMap::from([
        ("peer-1".to_string(), true),
        ("peer-2".to_string(), true),
        ("peer-3".to_string(), true),
    ]);
    let mut failing_peers = BTreeSet::new();
    let mut dropped = BTreeSet::new();

    sweep_pairings_after_drops(
        &admin,
        &store,
        &mut replay_connections,
        &mut failing_peers,
        &mut dropped,
    )
    .await
    .expect("steady-state sweep succeeds");

    assert_eq!(*store.sweep_snapshot_calls.lock().unwrap(), 1);
    assert_eq!(*store.load_applied_many_calls.lock().unwrap(), 0);
    assert_eq!(*admin.active_peers_calls.lock().unwrap(), 1);
    assert_eq!(*admin.list_replicators_calls.lock().unwrap(), 1);
    assert_eq!(*admin.resolve_collection_name_calls.lock().unwrap(), 1);
    assert!(admin.emitted.lock().unwrap().is_empty());

    // Mutate peer-1 so one peer performs an op and invalidates the replicator cache.
    store.desired.lock().unwrap().insert(
        "peer-1".into(),
        PairingDesired {
            replicator_addresses: set(&[&addr_1]),
            replicator_collections: set(&["AgentRequest", "AgentSession"]),
            template_ids: set(&["conversation"]),
            ..Default::default()
        },
    );
    sweep_pairings_after_drops(
        &admin,
        &store,
        &mut replay_connections,
        &mut failing_peers,
        &mut dropped,
    )
    .await
    .expect("mutating sweep succeeds");

    assert_eq!(*admin.active_peers_calls.lock().unwrap(), 2);
    // The mutating sweep reads once for its snapshot, once under the peer's replicator hold for
    // each of peer-1's two operations, once to verify peer-1 and once to refresh for the peers
    // after it: five reads beside the first sweep's one, never one per peer.
    let total_list_calls = *admin.list_replicators_calls.lock().unwrap();
    assert!(
        (5..=6).contains(&total_list_calls),
        "expected steady-state cache invalidation after mutation, got {total_list_calls} calls"
    );

    // Unreadable active_peers fails closed once per sweep, not once per peer.
    admin.fail_active_peers = true;
    sweep_pairings_after_drops(
        &admin,
        &store,
        &mut replay_connections,
        &mut failing_peers,
        &mut dropped,
    )
    .await
    .expect("sweep continues fail-closed when active_peers errors");
    assert_eq!(*admin.active_peers_calls.lock().unwrap(), 3);
}

#[nuclei::test]
async fn pairing_batch_scoping_reconciles_changed_peer_preserves_dropped_and_falls_back() {
    let peer_a_transport = "6fe391e1c69d66de633034ca40cda6d39ca1a3c94792f2f510add7d1421ea7a1";
    let peer_b_transport = "6fe391e1c69d66de633034ca40cda6d39ca1a3c94792f2f510add7d1421ea7b2";
    let addr_a = format!("{peer_a_transport}@127.0.0.1:56201");
    let addr_b = format!("{peer_b_transport}@127.0.0.1:56202");
    let filter_a = one_filter("AgentRequest", "requester_did", "did:key:peer-a");
    let filter_b = one_filter("AgentRequest", "requester_did", "did:key:peer-b");

    let sweep_completed = Arc::new(nuclei::sync::Notify::new());
    let store = CountingScopedStore {
        desired: Mutex::new(BTreeMap::from([
            (
                "peer-a".into(),
                PairingDesired {
                    replicator_addresses: set(&[&addr_a]),
                    replicator_collections: set(&["AgentRequest"]),
                    replicator_filter: filter_a.clone(),
                    template_ids: set(&["agent-target-host"]),
                },
            ),
            (
                "peer-b".into(),
                PairingDesired {
                    replicator_addresses: set(&[&addr_b]),
                    replicator_collections: set(&["AgentRequest"]),
                    replicator_filter: filter_b.clone(),
                    template_ids: set(&["agent-target-host"]),
                },
            ),
        ])),
        applied: Mutex::new(BTreeMap::from([
            (
                "peer-a".into(),
                PairingApplied {
                    replicator_addresses: set(&[&addr_a]),
                    replicator_filter: filter_a.clone(),
                },
            ),
            (
                "peer-b".into(),
                PairingApplied {
                    replicator_addresses: set(&[&addr_b]),
                    replicator_filter: filter_b.clone(),
                },
            ),
        ])),
        doc_peers: Mutex::new(rapidhash::RapidHashMap::from_iter([(
            "doc-peer-a".to_string(),
            "peer-a".to_string(),
        )])),
        sweep_completed: Some(sweep_completed.clone()),
        ..Default::default()
    };

    let admin = MockAdmin {
        active: Mutex::new(vec![peer_a_transport.into(), peer_b_transport.into()]),
        ..Default::default()
    };
    admin.replicators.lock().unwrap().insert(
        addr_a.clone(),
        RemoteReplicator {
            id: Some("rep-a".into()),
            collections: vec![mock_collection_id("AgentRequest")],
            address: Some(addr_a.clone()),
            filters: Some(mock_live_filters(&filter_a)),
        },
    );
    admin.replicators.lock().unwrap().insert(
        addr_b.clone(),
        RemoteReplicator {
            id: Some("rep-b".into()),
            collections: vec![mock_collection_id("AgentRequest")],
            address: Some(addr_b.clone()),
            filters: Some(mock_live_filters(&filter_b)),
        },
    );

    let event_bus = events::ChannelBus::new();
    let watched = [
        mock_collection_id("PeerPairingDesired"),
        mock_collection_id("PeerPairingApplied"),
    ];
    let subscription = gents_store::subscription_source::ChangeSubscription::from(
        event_bus.subscribe_collection_changes(watched.to_vec()),
    );
    let connections = event_bus.subscribe(&[events::EventName::PeerConnection]);
    let cancel = CancellationToken::new();
    let reconciler = run_pairing_reconciler_loop(
        &admin,
        &store,
        subscription,
        connections,
        crate::p2p_reconcile::intervals::DEFAULT_SWEEP,
        &cancel,
    );
    let mut reconciler = std::pin::pin!(reconciler);

    // Wait for initial startup sweep (installs/replays both peers).
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        while *store.completed_sweeps.lock().unwrap() < 1 {
            nuclei::select! {
                _ = sweep_completed.notified() => {}
                result = &mut reconciler => panic!("reconciler stopped: {result:?}"),
            }
        }
    })
    .await
    .expect("startup sweep finishes");

    // Disconnect both peers (records both in `dropped`, no sweep triggered).
    for peer in [peer_a_transport, peer_b_transport] {
        event_bus.publish(events::Message::peer_connection(
            events::PeerConnectionData {
                peer_id: peer.into(),
                connected: false,
            },
        ));
    }

    let before_scoped = *store.completed_sweeps.lock().unwrap();
    store.desired_reads.lock().unwrap().clear();
    let emit_update = |collection_id: &str, doc_id: &str| {
        let block = format!("{collection_id}:{doc_id}").into_bytes();
        let cid = defra_core::block::generate_cid_from_bytes(&block).unwrap();
        event_bus.publish(events::Message::update(events::Update::new(
            doc_id.to_owned(),
            cid,
            collection_id.to_owned(),
            block,
            false,
            true,
        )));
    };
    emit_update(&mock_collection_id("PeerPairingDesired"), "doc-peer-a");

    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        while *store.completed_sweeps.lock().unwrap() <= before_scoped {
            nuclei::select! {
                _ = sweep_completed.notified() => {}
                result = &mut reconciler => panic!("reconciler stopped: {result:?}"),
            }
        }
    })
    .await
    .expect("scoped sweep runs for peer-a");
    assert_eq!(
        *store.desired_reads.lock().unwrap(),
        vec!["peer-a".to_string()],
        "only peer-a should be reconciled; peer-b must be skipped"
    );

    // Now peer-b reconnects; its `dropped` entry must have been preserved by peer-a's scoped sweep.
    let before_reconnect = *store.completed_sweeps.lock().unwrap();
    store.desired_reads.lock().unwrap().clear();
    event_bus.publish(events::Message::peer_connection(
        events::PeerConnectionData {
            peer_id: peer_b_transport.into(),
            connected: true,
        },
    ));
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        while *store.completed_sweeps.lock().unwrap() <= before_reconnect {
            nuclei::select! {
                _ = sweep_completed.notified() => {}
                result = &mut reconciler => panic!("reconciler stopped: {result:?}"),
            }
        }
    })
    .await
    .expect("peer-b is reconciled after reconnect because dropped preserved it");
    assert!(
        store
            .desired_reads
            .lock()
            .unwrap()
            .contains(&"peer-b".to_string()),
        "peer-b's reconnect should reconcile peer-b"
    );

    // Unknown deleted doc falls back to full sweep (both peers read).
    let before_fallback = *store.completed_sweeps.lock().unwrap();
    store.desired_reads.lock().unwrap().clear();
    emit_update(&mock_collection_id("PeerPairingDesired"), "unknown-doc");
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, async {
        while *store.completed_sweeps.lock().unwrap() <= before_fallback {
            nuclei::select! {
                _ = sweep_completed.notified() => {}
                result = &mut reconciler => panic!("reconciler stopped: {result:?}"),
            }
        }
    })
    .await
    .expect("unknown deleted doc triggers full sweep");
    let fallback_reads = store.desired_reads.lock().unwrap().clone();
    assert_eq!(fallback_reads.len(), 2);
    assert!(fallback_reads.contains(&"peer-a".to_string()));
    assert!(fallback_reads.contains(&"peer-b".to_string()));

    cancel.cancel();
    nuclei::time::timeout(gents_store::test_support::STALL_CEILING, &mut reconciler)
        .await
        .expect("cancellation must stop the reconciler");
}

#[nuclei::test]
async fn graphql_pairing_state_store_load_sweep_snapshot_and_lookup_changed_doc_peers() {
    let dir = tempfile::tempdir().unwrap();
    let key_path = dir.path().join("node.key");
    let identity: Arc<dyn gents_store::identity::NodeIdentity> = Arc::new(
        gents_store::identity::KeyIdentity::load_or_create(key_path, None).unwrap(),
    );
    let signing_key = gents_store::identity::load_file_identity(&dir.path().join("node.key"))
        .unwrap()
        .private_key_bytes();
    let node = Arc::new(
        EmbeddedNode::builder()
            .with_node_identity_did(identity.did())
            .with_signing_key(defra_node::SigningKey::Ed25519(signing_key))
            .with_node_acp_enabled()
            .build()
            .await
            .unwrap(),
    );
    gents_store::test_support::acp_policies::install_identity_acp_policies(&node)
        .await
        .unwrap();
    gents_store::schema::ensure_runtime_schemas(&node)
        .await
        .unwrap();

    let runtime = ::identity::Did::new(identity.did()).unwrap();
    let access = gents_store::config_client::ConfigAccess::local_as(node.clone(), runtime.clone());
    let desired_resp = access
        .write(
            "test.sweep_snapshot.desired",
            &format!(
                r#"mutation {{ create_PeerPairingDesired(input: {{ peer_id: "peer-one", node_did: "{}", actor_did: "{}", source: "manual", template: "conversation", collections: ["AgentRequest"], replicator_addresses: ["peer-one@127.0.0.1:4001"], parent_linked: false }}) {{ _docID }} }}"#,
                gents_store::graphql::escape_graphql_string(identity.did()),
                gents_store::graphql::escape_graphql_string(identity.did()),
            ),
        )
        .await
        .unwrap();
    let desired_doc =
        gents_store::graphql::created_doc_id(&desired_resp, "PeerPairingDesired").unwrap();

    let store = GraphqlPairingStateStore::for_explicit_desired(node.clone(), identity.clone());
    store
        .persist_applied(
            "peer-one",
            &LoadedPairingApplied {
                state: PairingApplied {
                    replicator_addresses: set(&["peer-one@127.0.0.1:4001"]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let snapshot = store.load_sweep_snapshot().await.unwrap();
    assert_eq!(snapshot.peer_ids, set(&["peer-one"]));
    assert!(snapshot.applied.contains_key("peer-one"));
    assert_eq!(
        snapshot.doc_peers.get(&desired_doc).map(String::as_str),
        Some("peer-one")
    );
    let applied_doc = snapshot.applied["peer-one"].doc_id.clone().unwrap();
    let lookup = store
        .lookup_changed_doc_peers(
            std::slice::from_ref(&desired_doc),
            &[applied_doc.clone(), "missing-doc".to_string()],
        )
        .await
        .unwrap()
        .expect("GraphQL store supports targeted doc lookup");
    assert_eq!(
        lookup.matched.get(&desired_doc).map(String::as_str),
        Some("peer-one")
    );
    assert_eq!(
        lookup.matched.get(&applied_doc).map(String::as_str),
        Some("peer-one")
    );
    assert!(!lookup.matched.contains_key("missing-doc"));

    node.shutdown().await.unwrap();
}
