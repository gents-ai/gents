use std::collections::BTreeMap;

use super::plugin_lifecycle::{install, tests::fixture};

#[nuclei::test]
async fn generated_local_publication_survives_notification_outcomes() {
    for case in gents_lean_vocab::families::plugin_resources_publication::cases::<String, String>()
    {
        let home = tempfile::tempdir().unwrap();
        let (_previous_dir, _, previous) = fixture("1.0.0", false);
        if case.input.previous {
            install(
                home.path(),
                &previous,
                false,
                super::plugin_lifecycle::PluginSlotBindings {
                    owner: None,
                    bindings: &BTreeMap::new(),
                },
                crate::pack::InstalledVia::Operator,
                super::PackSource::local(std::path::Path::new("fixture.afb")),
                |_, _| async { Ok(()) },
            )
            .await
            .unwrap();
        }
        let (_next_dir, _, next) = fixture("2.0.0", false);
        let bindings = BTreeMap::new();
        match case.input.outcome.as_str() {
            "local_failure" => {
                let result = crate::plugin::install::install_pack_plugins_and_publish(
                    home.path(),
                    next.manifest(),
                    next.digest(),
                    |path| next.asset(path),
                    false,
                    |_| {
                        assert!(crate::plugin::store::try_lock_store(home.path()).is_err());
                        anyhow::bail!("rejected local publication")
                    },
                );
                assert!(result.is_err());
            }
            "notification_success" => {
                let notify_home = home.path().to_owned();
                install(
                    home.path(),
                    &next,
                    false,
                    super::plugin_lifecycle::PluginSlotBindings {
                        owner: None,
                        bindings: &bindings,
                    },
                    crate::pack::InstalledVia::Operator,
                    super::PackSource::local(std::path::Path::new("fixture.afb")),
                    move |_, _| async move {
                        assert!(crate::plugin::store::try_lock_store(&notify_home).is_err());
                        Ok(())
                    },
                )
                .await
                .unwrap();
            }
            "notification_failure" => {
                let notify_home = home.path().to_owned();
                let result = install(
                    home.path(),
                    &next,
                    false,
                    super::plugin_lifecycle::PluginSlotBindings {
                        owner: None,
                        bindings: &bindings,
                    },
                    crate::pack::InstalledVia::Operator,
                    super::PackSource::local(std::path::Path::new("fixture.afb")),
                    move |_, _| async move {
                        assert!(crate::plugin::store::try_lock_store(&notify_home).is_err());
                        Err(super::PluginStoreChangeError::Unconfirmed(anyhow::anyhow!(
                            "notification response unavailable"
                        )))
                    },
                )
                .await;
                assert!(result.is_err());
            }
            "notification_cancelled" => {
                let reached = std::sync::Arc::new(nuclei::sync::Notify::new());
                let release = std::sync::Arc::new(nuclei::sync::Notify::new());
                let caller_home = home.path().to_owned();
                let notify_home = caller_home.clone();
                let reached_notify = reached.clone();
                let release_notify = release.clone();
                let operation = nuclei::spawn(async move {
                    install(
                        &caller_home,
                        &next,
                        false,
                        super::plugin_lifecycle::PluginSlotBindings {
                            owner: None,
                            bindings: &bindings,
                        },
                        crate::pack::InstalledVia::Operator,
                        super::PackSource::local(std::path::Path::new("fixture.afb")),
                        move |_, _| async move {
                            assert!(crate::plugin::store::try_lock_store(&notify_home).is_err());
                            reached_notify.notify_one();
                            release_notify.notified().await;
                            Ok(())
                        },
                    )
                    .await
                });
                nuclei::time::timeout(std::time::Duration::from_secs(20), reached.notified())
                    .await
                    .unwrap();
                operation.abort();
                assert!(operation.join().await.unwrap_err().is_cancelled());
                assert!(crate::plugin::store::try_lock_store(home.path()).is_err());
                release.notify_one();
                let wait_home = home.path().to_owned();
                let guard = nuclei::time::timeout(
                    std::time::Duration::from_secs(20),
                    nuclei::task::spawn_blocking(move || {
                        crate::plugin::store::lock_store(&wait_home)
                    }),
                )
                .await
                .unwrap()
                .unwrap();
                drop(guard);
            }
            other => panic!("unknown modeled publication outcome {other}"),
        }
        let pin = super::read_home_install(home.path(), "fixture/native_echo_pack").unwrap();
        let visible = pin.as_ref().map(|pin| pin.version.clone());
        let records = crate::plugin::store::list_records(home.path()).unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| record.version.clone())
                .collect::<Vec<_>>(),
            visible.iter().cloned().collect::<Vec<_>>(),
            "{:?}",
            case.input
        );
        assert!(
            crate::plugin::store::try_lock_store(home.path()).is_ok(),
            "{:?}",
            case.input
        );
        case.check(visible.map(|version| match version.as_str() {
            "2.0.0" => "new".to_owned(),
            "1.0.0" => "previous".to_owned(),
            other => panic!("unknown fixture version {other}"),
        }));
    }
}

#[nuclei::test]
async fn home_removal_excludes_reinstall_until_pin_and_records_are_removed() {
    let home = tempfile::tempdir().unwrap();
    let (_dir, _, archive) = fixture("1.0.0", false);
    let bindings = BTreeMap::new();
    install(
        home.path(),
        &archive,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &bindings,
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let prepare_error = super::plugin_lifecycle::remove_local(
        home.path(),
        "fixture/native_echo_pack",
        |_| -> anyhow::Result<()> {
            assert!(crate::plugin::install::install_pack_plugins(
                home.path(),
                archive.manifest(),
                archive.digest(),
                |path| archive.asset(path),
                false,
            )
            .is_err());
            anyhow::bail!("cache is in use")
        },
        |()| Ok(()),
    );
    assert!(prepare_error.is_err());
    assert!(
        super::read_home_install(home.path(), "fixture/native_echo_pack")
            .unwrap()
            .is_some()
    );
    assert_eq!(
        crate::plugin::store::list_records(home.path())
            .unwrap()
            .len(),
        1
    );

    let removal = super::plugin_lifecycle::remove_local(
        home.path(),
        "fixture/native_echo_pack",
        |_| Ok(()),
        |_| {
            assert!(crate::plugin::install::install_pack_plugins(
                home.path(),
                archive.manifest(),
                archive.digest(),
                |path| archive.asset(path),
                false,
            )
            .is_err());
            anyhow::bail!("cache cleanup failed")
        },
    )
    .unwrap();
    assert!(removal.cache_error.is_some());
    assert!(
        super::read_home_install(home.path(), "fixture/native_echo_pack")
            .unwrap()
            .is_none()
    );
    assert!(crate::plugin::store::list_records(home.path())
        .unwrap()
        .is_empty());
    install(
        home.path(),
        &archive,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &bindings,
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    assert!(
        super::read_home_install(home.path(), "fixture/native_echo_pack")
            .unwrap()
            .is_some()
    );
}

#[nuclei::test]
async fn non_pin_notification_rejection_restores_previous_plugin_and_home_record() {
    let home = tempfile::tempdir().unwrap();
    let (_old_dir, _, old) = nuclei::task::spawn_blocking(|| fixture("1.0.0", false))
        .join()
        .await
        .unwrap();
    install(
        home.path(),
        &old,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let old_home = super::read_home_install(home.path(), "fixture/native_echo_pack")
        .unwrap()
        .unwrap();
    let old_plugin =
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
    let (next_dir, _, _) = nuclei::task::spawn_blocking(|| fixture("2.0.0", false))
        .join()
        .await
        .unwrap();
    let bytes = nuclei::task::spawn_blocking(|| {
        crate::plugin::test_fixtures::build_plugin_afb(
            &crate::plugin::test_fixtures::constant_output_wat(br#"{"replacement":true}"#),
        )
    })
    .join()
    .await
    .unwrap();
    std::fs::write(
        next_dir.path().join("source/plugins/native_echo.afb"),
        bytes,
    )
    .unwrap();
    let (packed, _) = crate::pack::archive::pack_dir(&next_dir.path().join("source")).unwrap();
    let next = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
    let (_identity_dir, runtime, node, access) = super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime).to_owned();
    let binding = gents_store::identity::provision_agent_identity(&runtime).unwrap();
    let input = serde_json::json!({"agent_did":binding.agent_did, "creation_nonce":binding.creation_nonce,
        "node_did":owner, "context_id":"missing", "inference_profile_id":"profile"});
    access.transact_write("test.dangling_agent", |txn| {
        let input = &input;
        Box::pin(async move {
            txn.execute_client_signed_create(
                "mutation($input: AgentMutationInputArg!) { create_Agent(input: $input) { _docID } }",
                &serde_json::json!({"input":input}), gents_protocol::schemas::AGENT,
            ).await.map(|_| ())
        })
    }).await.unwrap();
    let notify_access = access.clone();
    let notify_home = home.path().to_owned();
    let original_digest = old_plugin.digest.clone();
    let notify_owner = owner.clone();
    let error = install(
        home.path(),
        &next,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: Some(&owner),
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        move |identity, changes| async move {
            let staged =
                crate::plugin::store::read_record(&notify_home, "fixture", "native_echo").unwrap();
            assert_ne!(staged.digest, original_digest);
            super::record_staged_plugin_store_change(
                &notify_access,
                &notify_owner,
                super::PluginStoreLocation {
                    home: &notify_home,
                    coordinate: &identity.coordinate,
                },
                Some(&identity),
                &changes,
                &[],
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("references missing context"),
        "{error:#}"
    );
    assert_eq!(
        super::read_home_install(home.path(), "fixture/native_echo_pack").unwrap(),
        Some(old_home)
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
        old_plugin
    );
    node.shutdown().await.expect("node shutdown");
}

/// A fence the publishing transaction reads as broken publishes nothing: the
/// home's record and the plugin store stay on the build they held.
#[nuclei::test]
async fn a_broken_publication_fence_publishes_nothing() {
    let home = tempfile::tempdir().unwrap();
    let (old_dir, _, _) = nuclei::task::spawn_blocking(|| fixture("1.0.0", false))
        .join()
        .await
        .unwrap();
    let (packed, _) = crate::pack::archive::pack_dir(&old_dir.path().join("source")).unwrap();
    let old = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
    install(
        home.path(),
        &old,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: None,
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        |_, _| async { Ok(()) },
    )
    .await
    .unwrap();
    let old_home = super::read_home_install(home.path(), "fixture/native_echo_pack")
        .unwrap()
        .unwrap();
    let old_plugin =
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap();
    let (next_dir, _, _) = nuclei::task::spawn_blocking(|| fixture("2.0.0", false))
        .join()
        .await
        .unwrap();
    let bytes = nuclei::task::spawn_blocking(|| {
        crate::plugin::test_fixtures::build_plugin_afb(
            &crate::plugin::test_fixtures::constant_output_wat(br#"{"fenced":true}"#),
        )
    })
    .join()
    .await
    .unwrap();
    std::fs::write(
        next_dir.path().join("source/plugins/native_echo.afb"),
        bytes,
    )
    .unwrap();
    let (packed, _) = crate::pack::archive::pack_dir(&next_dir.path().join("source")).unwrap();
    let next = crate::pack::archive::PackArchive::from_bytes(&packed).unwrap();
    let (_identity_dir, runtime, node, access) = super::agent_bindings::tests::fixture().await;
    let owner = gents_store::identity::NodeIdentity::did(&runtime).to_owned();
    let notify_home = home.path().to_owned();
    let notify_owner = owner.clone();
    let error = install(
        home.path(),
        &next,
        false,
        super::plugin_lifecycle::PluginSlotBindings {
            owner: Some(&owner),
            bindings: &BTreeMap::new(),
        },
        crate::pack::InstalledVia::Operator,
        super::PackSource::local(std::path::Path::new("fixture.afb")),
        move |identity, changes| async move {
            super::record_staged_plugin_store_change_as_with_node_binding(
                &access,
                &notify_owner,
                None,
                super::PluginStoreLocation {
                    home: &notify_home,
                    coordinate: &identity.coordinate,
                },
                Some(&identity),
                super::PluginStageContext {
                    node_binding: None,
                    changes: Some(&changes),
                    pin_migration: None,
                    fence: Some(&crate::test_support::ChangedFence),
                    retired: false,
                },
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
        },
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:#}").contains("the input this publication was admitted from changed"),
        "{error:#}"
    );
    assert_eq!(
        super::read_home_install(home.path(), "fixture/native_echo_pack").unwrap(),
        Some(old_home)
    );
    assert_eq!(
        crate::plugin::store::read_record(home.path(), "fixture", "native_echo").unwrap(),
        old_plugin
    );
    node.shutdown().await.expect("node shutdown");
}
