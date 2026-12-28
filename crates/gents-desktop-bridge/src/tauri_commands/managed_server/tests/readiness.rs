use super::*;

#[tokio::test]
async fn a_slow_booting_runtime_is_waited_on_until_it_publishes_readiness() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let probes = AtomicUsize::new(0);
    let ready = await_runtime_readiness(
        Duration::from_secs(5),
        Duration::from_millis(5),
        || {
            let attempt = probes.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(if attempt < 5 {
                    PortReadiness::NotListening
                } else {
                    PortReadiness::Ready(ready_status("did:key:slow"))
                })
            }
        },
        || async { Ok(NativeProgress::Loaded) },
        || async { None },
    )
    .await
    .expect("a loaded job that is still booting is waited on");

    let Readiness::Ready(ready) = ready else {
        panic!("expected readiness");
    };
    assert_eq!(ready.node_did.as_deref(), Some("did:key:slow"));
    assert_eq!(probes.load(Ordering::SeqCst), 6);
}

#[test]
fn this_homes_runtime_is_ready_only_once_it_reports_ready() {
    let did = "did:key:managed";
    let payload = |lifecycle: serde_json::Value| {
        serde_json::json!({
            "node_did": did,
            "node_name": "Managed",
            "graphql": "http://127.0.0.1:9191/api/v0/graphql",
            gents_protocol::serve_lifecycle::STATUS_LIFECYCLE_FIELD: lifecycle,
        })
    };
    for booting in [serde_json::Value::Null, serde_json::json!("starting")] {
        assert!(matches!(
            classify_port_payload(9191, Some(did), payload(booting)),
            PortReadiness::Booting
        ));
    }
    let PortReadiness::Ready(status) =
        classify_port_payload(9191, Some(did), payload(serde_json::json!("ready")))
    else {
        panic!("a runtime that reports ready is ready");
    };
    assert_eq!(status.node_did.as_deref(), Some(did));
    assert!(matches!(
        classify_port_payload(
            9191,
            Some("did:key:other"),
            payload(serde_json::json!("ready"))
        ),
        PortReadiness::Foreign(ForeignRuntime { port: 9191, .. })
    ));
}

#[tokio::test(start_paused = true)]
async fn a_booting_runtime_is_waited_on_until_it_reports_ready() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let probes = AtomicUsize::new(0);
    let ready = await_runtime_readiness(
        Duration::from_secs(5),
        Duration::from_millis(5),
        || {
            let attempt = probes.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(if attempt < 3 {
                    PortReadiness::Booting
                } else {
                    PortReadiness::Ready(ready_status("did:key:booted"))
                })
            }
        },
        || async { Ok(NativeProgress::Loaded) },
        || async { None },
    )
    .await
    .expect("a bound runtime that is still starting is waited on");
    assert!(matches!(ready, Readiness::Ready(_)));
    assert_eq!(probes.load(Ordering::SeqCst), 4);
}

#[tokio::test]
async fn a_runtime_that_predates_readiness_fails_the_wait_at_once() {
    let error = tokio::time::timeout(
        Duration::from_secs(5),
        await_runtime_readiness(
            Duration::from_secs(300),
            Duration::from_millis(5),
            || async {
                Ok(PortReadiness::Outdated {
                    version: Some("0.18.2".to_string()),
                })
            },
            || async { Ok(NativeProgress::Loaded) },
            || async { None },
        ),
    )
    .await
    .expect("an outdated runtime is not waited on")
    .unwrap();
    let Readiness::Outdated { message, selected } = error else {
        panic!("expected an outdated observation");
    };
    assert!(!selected);
    assert!(message.contains("(v0.18.2) predates this app"), "{message}");
}

#[test]
fn an_older_runtime_without_the_lifecycle_field_is_outdated() {
    let did = "did:key:managed";
    let observed = classify_port_payload(
        9191,
        Some(did),
        serde_json::json!({ "node_did": did, "version": "0.18.2", "status": "ok" }),
    );
    let PortReadiness::Outdated { version } = observed else {
        panic!("an older runtime is outdated, not booting");
    };
    assert_eq!(version.as_deref(), Some("0.18.2"));
}

#[tokio::test(start_paused = true)]
async fn a_booting_runtime_past_the_bound_is_left_running() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let probes = AtomicUsize::new(0);
    let error = await_runtime_readiness(
        Duration::from_millis(60),
        Duration::from_millis(5),
        || {
            let attempt = probes.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(if attempt < 4 {
                    PortReadiness::NotListening
                } else {
                    PortReadiness::Booting
                })
            }
        },
        || async { Ok(NativeProgress::Loaded) },
        || async { None },
    )
    .await
    .expect_err("the wait is bounded");
    assert!(matches!(error, StartError::StillBooting(_)), "{error}");

    let started = tokio::time::Instant::now();
    await_runtime_readiness(
        Duration::from_millis(200),
        Duration::from_millis(5),
        || {
            let elapsed = started.elapsed();
            async move {
                Ok(if elapsed < Duration::from_millis(150) {
                    PortReadiness::NotListening
                } else if elapsed < Duration::from_millis(300) {
                    PortReadiness::Booting
                } else {
                    PortReadiness::Ready(ready_status("did:key:migrated"))
                })
            }
        },
        || async { Ok(NativeProgress::Loaded) },
        || async { None },
    )
    .await
    .expect("binding restarts the bound");
}

#[tokio::test]
async fn readiness_wait_fails_as_soon_as_the_service_stops() {
    let error = await_runtime_readiness(
        Duration::from_secs(60),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || async { Ok(NativeProgress::Stopped) },
        || async { None },
    )
    .await
    .expect_err("an exited service must not be waited on");
    assert!(error.to_string().contains("stopped"), "{error}");
}

#[tokio::test]
async fn a_crash_looping_service_fails_with_its_exit_reason() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let observations = AtomicUsize::new(0);
    let error = await_runtime_readiness(
        Duration::from_secs(60),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || {
            let seen = observations.fetch_add(1, Ordering::SeqCst) as u64;
            async move { Ok(NativeProgress::Exited(service_exit(1 + seen / 4))) }
        },
        || async { None },
    )
    .await
    .expect_err("a crash loop must not be waited out");
    assert!(error.to_string().contains("exit code 78"), "{error}");
    assert!(error.to_string().contains("keeps exiting"), "{error}");
    assert_eq!(observations.load(Ordering::SeqCst), 9);
}

fn refused_store_exit(restarts: u64) -> gents_service::native_service::ServiceExit {
    gents_service::native_service::ServiceExit {
        reason: format!(
            "exited with code {}",
            gents_service::native_service::INCOMPATIBLE_STORE_EXIT_CODE
        ),
        restarts,
        clean: false,
        code: Some(gents_service::native_service::INCOMPATIBLE_STORE_EXIT_CODE),
    }
}

#[tokio::test]
async fn an_unloaded_refused_job_keeps_the_store_diagnosis() {
    use gents_protocol::operations::install_repair::{IncompatibleStore, IncompatibleStoreKind};
    let error = await_runtime_readiness(
        Duration::ZERO,
        Duration::ZERO,
        || async { Ok(PortReadiness::NotListening) },
        || async {
            Ok(NativeProgress::Refused(IncompatibleStore {
                kind: IncompatibleStoreKind::OtherVersionSchema,
                data_path: "home/store".into(),
            }))
        },
        || async { None },
    )
    .await
    .expect_err("the home remains refused after bootout");
    assert_eq!(
        error.bridge().unwrap().code,
        BridgeErrorCode::IncompatibleLocalStore
    );
}

#[tokio::test]
async fn a_refused_store_fails_the_start_typed_on_its_first_exit() {
    let error = await_runtime_readiness(
        Duration::from_secs(60),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || async { Ok(NativeProgress::Exited(refused_store_exit(0))) },
        || async { None },
    )
    .await
    .expect_err("a refused store is final");
    let typed = error.bridge().expect("typed bridge error");
    assert_eq!(typed.code, BridgeErrorCode::IncompatibleLocalStore);
}

#[tokio::test]
async fn a_refused_store_fails_typed_even_while_status_reports_booting() {
    for code in [
        gents_service::native_service::INCOMPATIBLE_STORE_EXIT_CODE,
        gents_service::native_service::INSECURE_KEY_EXIT_CODE,
        gents_service::native_service::FOREIGN_STORE_EXIT_CODE,
    ] {
        let error = await_runtime_readiness(
            Duration::from_secs(60),
            Duration::from_millis(5),
            || async { Ok(PortReadiness::Booting) },
            || async move {
                Ok(NativeProgress::Exited(
                    gents_service::native_service::ServiceExit {
                        reason: format!("exited with code {code}"),
                        restarts: 0,
                        clean: false,
                        code: Some(code),
                    },
                ))
            },
            || async { None },
        )
        .await
        .expect_err("a refused store is final");
        assert_eq!(
            error.bridge().map(|error| error.code),
            Some(BridgeErrorCode::IncompatibleLocalStore),
            "exit {code}"
        );
        assert!(refused_kind(&error).is_some(), "exit {code}");
    }
}

#[test]
fn a_refused_store_exit_reports_an_incompatible_home_not_a_crash_loop() {
    let native = gents_service::native_service::NativeServiceStatus {
        installed: true,
        running: false,
        job_loaded: true,
        enabled: true,
        requires_approval: false,
        detail: None,
        background_item: Default::default(),
        failed: false,
    };
    let managed = ManagedServerRuntimeState {
        incompatible_store: Some(lineage_refusal(PathBuf::from("/tmp/.gents/data"))),
        ..Default::default()
    };
    let status = status_from(
        &managed,
        None,
        Some(&native),
        Some(&refused_store_exit(0)),
        None,
    );
    assert_eq!(status.state, ManagedServerState::Failed);
    assert_eq!(
        status.error_code,
        Some(BridgeErrorCode::IncompatibleLocalStore)
    );
    assert!(status
        .error
        .as_deref()
        .is_some_and(|error| error.contains("/tmp/.gents")));

    let starting = ManagedServerRuntimeState {
        starting: true,
        ..Default::default()
    };
    let status = status_from(
        &starting,
        None,
        Some(&native),
        Some(&refused_store_exit(0)),
        None,
    );
    assert_eq!(status.state, ManagedServerState::Starting);
    assert_eq!(
        status.error_code, None,
        "a start in progress reports its own failure"
    );

    let exit = service_exit(3);
    let crashed = status_from(
        &ManagedServerRuntimeState::default(),
        None,
        Some(&native),
        Some(&exit),
        Some((&exit, 3)),
    );
    assert_eq!(crashed.state, ManagedServerState::Failed);
    assert_eq!(crashed.error_code, None);
}

#[tokio::test]
async fn a_single_exit_between_respawns_is_not_a_crash_loop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let observations = AtomicUsize::new(0);
    let ready = await_runtime_readiness(
        Duration::from_secs(5),
        Duration::from_millis(1),
        || {
            let seen = observations.load(Ordering::SeqCst);
            async move {
                Ok(if seen >= 30 {
                    PortReadiness::Ready(ready_status("did:key:respawned"))
                } else {
                    PortReadiness::NotListening
                })
            }
        },
        || {
            let seen = observations.fetch_add(1, Ordering::SeqCst);
            async move {
                Ok(if seen < 20 {
                    NativeProgress::Exited(service_exit(0))
                } else {
                    NativeProgress::Loaded
                })
            }
        },
        || async { None },
    )
    .await
    .expect("an exit that waits out the respawn throttle keeps waiting");
    assert!(matches!(ready, Readiness::Ready(_)));
}

#[tokio::test]
async fn readiness_hands_a_blocked_job_to_the_approval_wait() {
    let readiness = await_runtime_readiness(
        Duration::from_secs(5),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || async { Ok(NativeProgress::AwaitingApproval) },
        || async { None },
    )
    .await
    .unwrap();
    assert!(matches!(readiness, Readiness::ApprovalRequired));
}

#[tokio::test]
async fn readiness_wait_is_bounded() {
    let error = await_runtime_readiness(
        Duration::from_millis(20),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || async { Ok(NativeProgress::Loaded) },
        || async { None },
    )
    .await
    .expect_err("a runtime that never becomes ready must time out");
    assert!(error
        .to_string()
        .contains("did not publish runtime readiness"));
}

#[tokio::test]
async fn a_missing_store_key_exit_is_not_an_incompatible_home() {
    let error = await_runtime_readiness(
        Duration::from_secs(60),
        Duration::from_millis(5),
        || async { Ok(PortReadiness::NotListening) },
        || async {
            Ok(NativeProgress::Failed(
                gents_service::native_service::ServiceExit {
                    reason: "exited with code 72".to_string(),
                    restarts: 1,
                    clean: false,
                    code: Some(gents_service::native_service::MISSING_STORE_KEY_EXIT_CODE),
                },
            ))
        },
        || async { None },
    )
    .await
    .expect_err("the start fails");
    assert!(error.bridge().is_none(), "{error}");
    assert!(refused_kind(&error).is_none(), "{error}");
}

#[tokio::test]
async fn stopped_selected_managed_runtime_is_not_judged_against_desktop_build_schema() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join(".gents");
    std::fs::create_dir_all(home.join("data")).unwrap();
    std::fs::create_dir_all(home.join("keys")).unwrap();
    std::fs::write(home.join("keys/local.key"), b"node key").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(
            home.join("keys/local.key"),
            std::fs::Permissions::from_mode(0o600),
        )
        .unwrap();
    }
    std::fs::write(home.join("data/wal_000019.log"), b"wal").unwrap();
    std::fs::write(home.join("data/MANIFEST"), b"REGOMAN older store").unwrap();

    assert!(
        matches!(
            classify_stopped_progress(NativeProgress::Stopped, false, &home).await,
            NativeProgress::Stopped
        ),
        "a selected managed runtime must not be marked refused by the desktop build's schema"
    );
    assert!(
        matches!(
            classify_stopped_progress(NativeProgress::Stopped, true, &home).await,
            NativeProgress::Refused(_)
        ),
        "the desktop build's own runtime still surfaces its refused store when stopped"
    );
}
