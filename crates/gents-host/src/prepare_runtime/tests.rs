use std::sync::{Arc, Mutex};

use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use clap::Parser as _;
use gents_store::identity::{KeyIdentity, NodeIdentity as _};

use super::*;

type SeenCommands = Arc<Mutex<Vec<RuntimeControlCommand>>>;
type ControlState = (Arc<KeyIdentity>, SeenCommands, String);

#[test]
fn custody_refusals_preserve_key_access_without_reclassifying_authorization() {
    for error in [
        anyhow::Error::new(
            gents_store::local::store_key::StoreKeyUnavailable::Refused {
                data_path: std::path::PathBuf::from("fixture/data"),
                code: -25308,
            },
        ),
        anyhow::Error::new(gents_store::identity::IdentityKeyUnavailable {
            label: "fixture-identity".to_owned(),
            code: -25308,
        }),
    ] {
        assert_eq!(
            refusal_reason(&error.context("loading recorded runtime keys")),
            RuntimePreparationRefusal::KeyAccess
        );
    }
    assert_eq!(
        refusal_reason(&anyhow::Error::from(refusal(
            RuntimePreparationRefusal::Credentials,
            "operator authorization refused"
        ))),
        RuntimePreparationRefusal::Credentials
    );
    assert_eq!(
        refusal_reason(&anyhow::anyhow!("key access refused")),
        RuntimePreparationRefusal::Failed
    );
}

struct ControlNode {
    endpoint: url::Url,
    identity: Arc<KeyIdentity>,
    seen: SeenCommands,
    _server: nuclei::Task<()>,
    _home: tempfile::TempDir,
}

async fn control_node(tamper: bool) -> ControlNode {
    control_node_with_build(tamper, "b".repeat(64)).await
}

async fn control_node_with_build(tamper: bool, build: String) -> ControlNode {
    let home = tempfile::tempdir().unwrap();
    let identity = Arc::new(KeyIdentity::load_or_create(home.path().join("key"), None).unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new()
        .route(
            "/status",
            get(|State((identity, _, _)): State<ControlState>| async move {
                Json(serde_json::json!({
                    "node_did": identity.did(),
                    "tool_ceiling": "meta-only",
                    "tool_root_error": null,
                    "cli_tools": [],
                }))
            }),
        )
        .route(
            RUNTIME_CONTROL_PATH,
            post(
                move |State((identity, seen, build)): State<ControlState>,
                      Json(command): Json<RuntimeControlCommand>| async move {
                    seen.lock().unwrap().push(command.clone());
                    let disposition = match command.operation {
                        RuntimeOperation::Observe => RuntimeControlDisposition::Observed,
                        RuntimeOperation::Retire { .. } => RuntimeControlDisposition::Busy,
                        RuntimeOperation::RecyclePackServices { .. } => {
                            RuntimeControlDisposition::Recycled
                        }
                    };
                    let mut receipt = RuntimeControlReceipt {
                        version: RUNTIME_CONTROL_VERSION,
                        node_did: identity.did().to_owned(),
                        command_nonce: command.nonce.clone(),
                        command_digest: command.digest().unwrap(),
                        build,
                        capabilities: current_capabilities(),
                        replicated_schema: None,
                        lifecycle: ServeLifecycle::Ready,
                        retiring: false,
                        disposition,
                        observed_at: chrono::Utc::now().to_rfc3339(),
                        signature: Vec::new(),
                    };
                    gents_store::service::sign_control_receipt(identity.as_ref(), &mut receipt)
                        .await
                        .unwrap();
                    if tamper {
                        receipt.build = "a".repeat(64);
                    }
                    Json(receipt)
                },
            ),
        )
        .with_state((identity.clone(), seen.clone(), build));
    let (listener, addr) = gents_store::http_server::bind_loopback().await.unwrap();
    let endpoint = url::Url::parse(&format!("http://{addr}/api/v0/graphql")).unwrap();
    let server = gents_store::test_support::spawn_test_router_on(listener, app);
    ControlNode {
        endpoint,
        identity,
        seen,
        _server: server,
        _home: home,
    }
}

#[test]
fn preparation_endpoint_excludes_remote_hosts_credentials_and_ambiguous_routes() {
    for endpoint in [
        "http://192.0.2.1:9191/api/v0/graphql",
        "https://127.0.0.1:9191/api/v0/graphql",
        "http://user:password@127.0.0.1:9191/api/v0/graphql",
        "http://127.0.0.1:9191/api/v0/graphql?redirect=elsewhere",
        "http://127.0.0.1:9191/api/v0/graphql#other",
        "http://127.0.0.1:9191/other",
    ] {
        assert!(local_endpoint(endpoint).is_err(), "{endpoint}");
    }
    assert!(local_endpoint("http://127.0.0.1:9191/api/v0/graphql").is_ok());
    assert!(local_endpoint("http://[::1]:9191/api/v0/graphql").is_ok());
}

#[nuclei::test]
async fn preparation_control_verifies_live_receipts_and_rejects_tampering_or_foreign_node() {
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    let valid_node = control_node(false).await;
    let observed = control(
        &client,
        &valid_node.endpoint,
        valid_node.identity.did(),
        RuntimeOperation::Observe,
        None,
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(observed.build, "b".repeat(64));

    let foreign = tempfile::tempdir().unwrap();
    let foreign_identity = KeyIdentity::load_or_create(foreign.path().join("key"), None).unwrap();
    let foreign_error = control(
        &client,
        &valid_node.endpoint,
        foreign_identity.did(),
        RuntimeOperation::Observe,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(
        foreign_error.reason().unwrap(),
        RuntimePreparationRefusal::InvalidHome
    );
    assert_eq!(valid_node.seen.lock().unwrap().len(), 2);

    let tampered_node = control_node(true).await;
    let tampered_error = control(
        &client,
        &tampered_node.endpoint,
        tampered_node.identity.did(),
        RuntimeOperation::Observe,
        None,
    )
    .await
    .unwrap_err();
    assert_eq!(
        tampered_error.reason().unwrap(),
        RuntimePreparationRefusal::InvalidHome
    );
    assert_eq!(tampered_node.seen.lock().unwrap().len(), 1);
}

#[nuclei::test]
async fn preparation_control_refuses_a_runtime_without_the_control_endpoint() {
    let (addr, server) = gents_store::test_support::spawn_test_router(Router::new()).await;
    let endpoint = url::Url::parse(&format!("http://{addr}/api/v0/graphql")).unwrap();
    let result = control(
        &net::http::Client::new(gents_store::test_support::test_edge()),
        &endpoint,
        "did:key:fixture",
        RuntimeOperation::Observe,
        None,
    )
    .await;
    server.abort();
    let _ = server.join().await;
    assert_eq!(
        result.unwrap_err().reason().unwrap(),
        RuntimePreparationRefusal::Unsupported
    );
}

#[nuclei::test]
async fn preparation_busy_refusal_leaves_identity_store_and_saved_route_unchanged() {
    let node = control_node(false).await;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    record_home(&node, &home);
    let key = node._home.path().join("key");
    let init_before = std::fs::read(home.join("init.json")).unwrap();
    let state_before = std::fs::read(home.join("runtime.json")).unwrap();
    let key_before = std::fs::read(&key).unwrap();
    let store_claim = gents_store::local::home::lock_home_store(&home).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let result = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await;
    assert_eq!(
        refusal_reason(&result.unwrap_err()),
        RuntimePreparationRefusal::Busy
    );
    let commands = node.seen.lock().unwrap();
    assert_eq!(commands.len(), 2);
    assert!(matches!(commands[0].operation, RuntimeOperation::Observe));
    assert!(
        matches!(&commands[1].operation, RuntimeOperation::Retire { expected_build } if expected_build == &"b".repeat(64))
    );
    assert_ne!(commands[0].nonce, commands[1].nonce);
    assert_eq!(std::fs::read(home.join("init.json")).unwrap(), init_before);
    assert_eq!(
        std::fs::read(home.join("runtime.json")).unwrap(),
        state_before
    );
    assert_eq!(std::fs::read(key).unwrap(), key_before);
    assert!(!home.join("data").exists());
    drop(store_claim);
}

#[nuclei::test]
async fn changing_root_does_not_modify_a_busy_runtime() {
    let build = gents_store::service::executable_build_id().await.unwrap();
    let node = control_node_with_build(false, build).await;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    record_home(&node, &home);
    let init_before = std::fs::read(home.join("init.json")).unwrap();
    let state_before = std::fs::read(home.join("runtime.json")).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
        "--change-tool-root",
        root.path().to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let error = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await
    .unwrap_err();
    assert_eq!(refusal_reason(&error), RuntimePreparationRefusal::Busy);
    assert_eq!(std::fs::read(home.join("init.json")).unwrap(), init_before);
    assert_eq!(
        std::fs::read(home.join("runtime.json")).unwrap(),
        state_before
    );
    assert_eq!(node.seen.lock().unwrap().len(), 2);
}

#[test]
fn changed_root_requires_an_existing_absolute_directory() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("file");
    std::fs::write(&file, "fixture").unwrap();
    assert!(validate_requested_root("relative".into()).is_err());
    assert!(validate_requested_root(root.path().join("missing")).is_err());
    assert!(validate_requested_root(file).is_err());
    assert_eq!(
        validate_requested_root(root.path().to_path_buf()).unwrap(),
        root.path().canonicalize().unwrap()
    );
}

fn fixture_init_config(home: &Path, node_did: &str, key_path: &Path) -> StoredInitConfig {
    StoredInitConfig {
        home: home.to_string_lossy().into_owned(),
        node_name: "fixture".into(),
        node_did: node_did.to_owned(),
        key_path: Some(key_path.to_string_lossy().into_owned()),
        identity_backend: Some("file".into()),
        keychain_label: None,
        secure_enclave_label: None,
        tool_package: None,
        tool_ceiling: gents_service::args::ToolCeilingArg::MetaOnly,
        tool_root: None,
        store_encryption: None,
        document_acp: Default::default(),
        client_identity: None,
        registry: None,
    }
}

#[test]
fn live_authority_must_match_the_saved_ceiling_before_retirement() {
    let home = tempfile::tempdir().unwrap();
    let config = fixture_init_config(home.path(), "did:key:fixture", &home.path().join("key"));
    let valid = serde_json::json!({
        "node_did": config.node_did.as_str(),
        "tool_ceiling": "meta-only",
        "tool_root_error": null,
        "cli_tools": [],
    });
    assert!(validate_running_authority(&valid, &config).is_ok());
    for field in ["node_did", "tool_ceiling", "tool_root_error", "cli_tools"] {
        let mut missing = valid.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert!(
            validate_running_authority(&missing, &config).is_err(),
            "{field}"
        );
    }
    let mut mismatch = valid.clone();
    mismatch["tool_ceiling"] = serde_json::json!("readonly");
    assert!(validate_running_authority(&mismatch, &config).is_err());
    mismatch["tool_ceiling"] = serde_json::json!("meta-only");
    mismatch["cli_tools"] = serde_json::json!(["custom"]);
    assert!(validate_running_authority(&mismatch, &config).is_err());
}

#[nuclei::test]
async fn changed_root_does_not_retire_a_runtime_with_stricter_live_access() {
    let node = control_node(false).await;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let mut config = record_home(&node, &home);
    config.tool_ceiling = gents_service::args::ToolCeilingArg::Readwrite;
    gents_service::home_state::write_init_config(&home, &config).unwrap();
    let before = std::fs::read(home.join("init.json")).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
        "--change-tool-root",
        root.path().to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let error = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refusal_reason(&error),
        RuntimePreparationRefusal::Unavailable
    );
    assert_eq!(std::fs::read(home.join("init.json")).unwrap(), before);
    let commands = node.seen.lock().unwrap();
    assert_eq!(commands.len(), 1);
    assert!(matches!(commands[0].operation, RuntimeOperation::Observe));
}

#[test]
fn managed_root_change_rejects_conflicting_server_overrides() {
    for flag in ["--tool-root", "--tool-ceiling"] {
        let value = if flag == "--tool-root" {
            "/other"
        } else {
            "readonly"
        };
        assert!(crate::test_support::cli::Cli::try_parse_from([
            "gents",
            "prepare-runtime",
            "--change-tool-root",
            "/workspace",
            flag,
            value,
        ])
        .is_err());
    }
}

#[nuclei::test]
async fn changing_root_without_the_store_key_preserves_the_initialized_home() {
    let node = control_node(false).await;
    let home = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let home = home.path().canonicalize().unwrap();
    let mut config = record_home(&node, &home);
    config.store_encryption = Some(gents_store::local::store_key::StoreEncryption {
        version: gents_store::local::store_key::STORE_ENCRYPTION_VERSION,
        custody: gents_store::local::store_key::StoreKeyCustody::File,
    });
    gents_service::home_state::write_init_config(&home, &config).unwrap();
    std::fs::remove_file(home.join("runtime.json")).unwrap();
    let before = std::fs::read(home.join("init.json")).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
        "--change-tool-root",
        root.path().to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let error = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refusal_reason(&error),
        RuntimePreparationRefusal::Credentials
    );
    assert_eq!(std::fs::read(home.join("init.json")).unwrap(), before);
    assert!(!home.join("runtime.json").exists());
    assert!(node.seen.lock().unwrap().is_empty());
}

#[test]
fn changed_home_configuration_is_not_overwritten_at_readiness() {
    let home = tempfile::tempdir().unwrap();
    let original = fixture_init_config(home.path(), "did:key:fixture", &home.path().join("key"));
    gents_service::home_state::write_init_config(home.path(), &original).unwrap();
    let mut requested = original.clone();
    requested.tool_root = Some("/workspace".into());
    let mut concurrent = original.clone();
    concurrent.node_name = "updated by operator".into();
    gents_service::home_state::write_init_config(home.path(), &concurrent).unwrap();
    let before = std::fs::read(home.path().join("init.json")).unwrap();
    assert!(commit_root_change(home.path(), &original, &requested).is_err());
    assert_eq!(
        std::fs::read(home.path().join("init.json")).unwrap(),
        before
    );
}

fn record_home(node: &ControlNode, home: &Path) -> StoredInitConfig {
    let key = node._home.path().join("key");
    let config = fixture_init_config(home, node.identity.did(), &key);
    gents_service::home_state::write_init_config(home, &config).unwrap();
    gents_service::home_state::write_runtime_state(
        home,
        &StoredRuntimeState {
            home: config.home.clone(),
            graphql: node.endpoint.to_string(),
            node_name: config.node_name.clone(),
            node_did: config.node_did.clone(),
            default_agent_did: "fixture".into(),
            p2p_transport: "none".into(),
            p2p_peer_id: None,
            p2p_listen_addresses: Vec::new(),
            p2p_admission: None,
            p2p_hub_count: 0,
        },
    )
    .unwrap();
    config
}

#[nuclei::test]
async fn a_runtime_recorded_on_iroh_is_refused_before_it_is_observed() {
    let node = control_node(false).await;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    record_home(&node, &home);
    let state_path = home.join("runtime.json");
    let mut state: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
    state["p2p_transport"] = "iroh".into();
    std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
    let state_before = std::fs::read(&state_path).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let error = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refusal_reason(&error),
        RuntimePreparationRefusal::Unsupported
    );
    let message = format!("{error:#}");
    assert!(
        message.contains(&format!(
            "{} records p2p_transport \"iroh\"",
            state_path.display()
        )),
        "{message}"
    );
    assert!(
        message.contains(&format!("gents runtime reset --home {}", home.display())),
        "{message}"
    );
    assert!(node.seen.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(&state_path).unwrap(), state_before);
}

#[test]
fn prepare_runtime_transport_precedence_respects_cli_env_network_then_recorded() {
    let network_none = gents_service::network_settings::NetworkSettings {
        p2p_transport: Some(gents_service::args::P2pTransportArg::None),
        ..Default::default()
    };
    let network_empty = gents_service::network_settings::NetworkSettings::default();
    let parse_prepare = |argv: &[&str]| {
        let mut full = vec!["gents", "prepare-runtime"];
        full.extend_from_slice(argv);
        let cli = crate::test_support::cli::Cli::try_parse_from(full).unwrap();
        let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
            panic!("prepare-runtime command");
        };
        args.serve
    };

    {
        let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
        assert_eq!(
            parse_prepare(&["--p2p-transport", "pinc"]).resolve_p2p_transport(
                &network_none,
                Some(gents_service::args::P2pTransportArg::None)
            ),
            gents_service::args::P2pTransportArg::Pinc
        );
        assert_eq!(
            parse_prepare(&["--p2p-transport", "none"]).resolve_p2p_transport(
                &network_empty,
                Some(gents_service::args::P2pTransportArg::Pinc)
            ),
            gents_service::args::P2pTransportArg::None
        );
        assert_eq!(
            parse_prepare(&[]).resolve_p2p_transport(
                &network_none,
                Some(gents_service::args::P2pTransportArg::Pinc)
            ),
            gents_service::args::P2pTransportArg::None
        );
        assert_eq!(
            parse_prepare(&[]).resolve_p2p_transport(
                &network_empty,
                Some(gents_service::args::P2pTransportArg::None)
            ),
            gents_service::args::P2pTransportArg::None
        );
        assert_eq!(
            parse_prepare(&[]).resolve_p2p_transport(&network_empty, None),
            gents_service::args::P2pTransportArg::Pinc
        );
    }

    {
        let _env = gents_store::test_support::EnvVarGuard::set("GENTS_P2P_TRANSPORT", "pinc");
        assert_eq!(
            parse_prepare(&[]).resolve_p2p_transport(
                &network_none,
                Some(gents_service::args::P2pTransportArg::None)
            ),
            gents_service::args::P2pTransportArg::Pinc
        );
        assert_eq!(
            parse_prepare(&["--p2p-transport", "none"]).resolve_p2p_transport(
                &network_empty,
                Some(gents_service::args::P2pTransportArg::Pinc)
            ),
            gents_service::args::P2pTransportArg::None
        );
    }
}

#[nuclei::test]
async fn prepare_runtime_replaces_matching_build_when_transport_changes() {
    let build = gents_store::service::executable_build_id().await.unwrap();
    for (recorded_transport, persisted_transport, extra_arg) in [
        (
            "pinc",
            Some(gents_service::args::P2pTransportArg::None),
            None,
        ),
        ("pinc", None, Some("none")),
        (
            "none",
            Some(gents_service::args::P2pTransportArg::Pinc),
            None,
        ),
        ("none", None, Some("pinc")),
    ] {
        let node = control_node_with_build(false, build.clone()).await;
        let root = tempfile::tempdir().unwrap();
        let home = root.path().canonicalize().unwrap();
        record_home(&node, &home);
        let state_path = home.join("runtime.json");
        let mut state: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&state_path).unwrap()).unwrap();
        state["p2p_transport"] = recorded_transport.into();
        std::fs::write(&state_path, serde_json::to_vec(&state).unwrap()).unwrap();
        if let Some(transport) = persisted_transport {
            gents_service::network_settings::NetworkSettings {
                p2p_transport: Some(transport),
                ..Default::default()
            }
            .persist(&home)
            .unwrap();
        }
        let mut argv = vec!["gents", "prepare-runtime", "--home", home.to_str().unwrap()];
        if let Some(flag_val) = extra_arg {
            argv.push("--p2p-transport");
            argv.push(flag_val);
        }
        let cli = {
            let _unset = gents_store::test_support::EnvVarGuard::unset("GENTS_P2P_TRANSPORT");
            crate::test_support::cli::Cli::try_parse_from(argv).unwrap()
        };
        let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
            panic!("prepare-runtime command");
        };
        let error = prepare_inner(
            args,
            gents_store::test_support::test_edge(),
            std::sync::Arc::new(crate::test_support::TestServeClient),
        )
        .await
        .unwrap_err();
        assert_eq!(
            refusal_reason(&error),
            RuntimePreparationRefusal::Busy,
            "transport change ({recorded_transport} -> persisted={persisted_transport:?} arg={extra_arg:?}) must request retirement rather than returning Reused: {error:#}"
        );
        let seen = node.seen.lock().unwrap();
        assert!(
            seen.iter()
                .any(|cmd| matches!(cmd.operation, RuntimeOperation::Retire { .. })),
            "expected Retire command on transport change: {seen:?}"
        );
    }
}

#[nuclei::test]
async fn preparation_missing_store_key_refuses_before_requesting_retirement() {
    let node = control_node(false).await;
    let root = tempfile::tempdir().unwrap();
    let home = root.path().canonicalize().unwrap();
    let mut config = record_home(&node, &home);
    config.store_encryption = Some(gents_store::local::store_key::StoreEncryption {
        version: gents_store::local::store_key::STORE_ENCRYPTION_VERSION,
        custody: gents_store::local::store_key::StoreKeyCustody::File,
    });
    gents_service::home_state::write_init_config(&home, &config).unwrap();
    let init_before = std::fs::read(home.join("init.json")).unwrap();
    let state_before = std::fs::read(home.join("runtime.json")).unwrap();
    let cli = crate::test_support::cli::Cli::try_parse_from([
        "gents",
        "prepare-runtime",
        "--home",
        home.to_str().unwrap(),
    ])
    .unwrap();
    let Some(crate::test_support::cli::Command::PrepareRuntime(args)) = cli.command else {
        panic!("prepare-runtime command");
    };
    let error = prepare_inner(
        args,
        gents_store::test_support::test_edge(),
        std::sync::Arc::new(crate::test_support::TestServeClient),
    )
    .await
    .unwrap_err();
    assert_eq!(
        refusal_reason(&error),
        RuntimePreparationRefusal::Credentials
    );
    assert_eq!(node.seen.lock().unwrap().len(), 1);
    assert_eq!(std::fs::read(home.join("init.json")).unwrap(), init_before);
    assert_eq!(
        std::fs::read(home.join("runtime.json")).unwrap(),
        state_before
    );
    assert!(!gents_store::local::store_key::home_key_file(&home).exists());
    assert!(!home.join("data").exists());
}

#[nuclei::test]
async fn unavailable_observation_is_absent_but_cannot_authorize_retirement() {
    let (addr, server) = gents_store::test_support::spawn_test_router(Router::new().route(
        RUNTIME_CONTROL_PATH,
        post(|| async { axum::http::StatusCode::SERVICE_UNAVAILABLE }),
    ))
    .await;
    let endpoint = url::Url::parse(&format!("http://{addr}/api/v0/graphql")).unwrap();
    let client = net::http::Client::new(gents_store::test_support::test_edge());
    let observed = control(
        &client,
        &endpoint,
        "did:key:fixture",
        RuntimeOperation::Observe,
        None,
    )
    .await
    .unwrap();
    assert!(observed.is_none());
    let retired = control(
        &client,
        &endpoint,
        "did:key:fixture",
        RuntimeOperation::Retire {
            expected_build: "fixture".into(),
        },
        None,
    )
    .await;
    assert_eq!(
        retired.unwrap_err().reason().unwrap(),
        RuntimePreparationRefusal::Unavailable
    );
    server.abort();
    let _ = server.join().await;
}
