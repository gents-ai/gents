use super::*;

#[tokio::test]
async fn managed_readiness_reads_status_as_the_user_and_never_the_node_key() {
    use crate::client_test_support::mock_server::matchers::{method, path};
    use crate::client_test_support::mock_server::{Mock, MockServer, Request, ResponseTemplate};
    use identity::Identity as _;
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("node");
    let root = temp.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();
    let key_path = home.join("node.key");
    let identity = gents_store::identity::load_or_create_file_identity(&key_path).unwrap();
    let did = identity.did().unwrap().to_string();
    assert!(!gents_store::identity::can_mint_defradb_bearer(&did));
    let server = MockServer::start().await;
    let endpoint = url::Url::parse(&server.uri()).unwrap();
    let config = gents_service::server_host::ServerConfig {
        home: home.clone(),
        http_addr: "127.0.0.1".parse().unwrap(),
        http_port: endpoint.port().unwrap(),
    };
    let graphql = format!("{}/api/v0/graphql", server.uri());
    std::fs::write(
        home.join("init.json"),
        serde_json::json!({
            "node_name":"Local", "node_did":did, "key_path":key_path,
        })
        .to_string(),
    )
    .unwrap();
    std::fs::write(
        home.join("runtime.json"),
        serde_json::json!({
            "node_name":"Local", "node_did":did, "graphql":graphql,
        })
        .to_string(),
    )
    .unwrap();
    let public = serde_json::json!({
        "client_authentication": {"kind":"local"}, "service":"gents", "version":env!("CARGO_PKG_VERSION"),
        "lifecycle":"ready", "node_did":did, "graphql":graphql,
    });
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(signed_public(public.clone(), &key_path))
        .with_priority(2)
        .mount(&server)
        .await;
    let mut private = public;
    private["tool_ceiling"] = "readwrite".into();
    private["tool_root"] = root.to_string_lossy().into_owned().into();
    Mock::given(method("GET"))
        .and(path("/status"))
        .and(|request: &Request| {
            request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .is_some_and(|value| value.starts_with("Bearer ") && value.len() > 7)
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(private))
        .with_priority(1)
        .mount(&server)
        .await;
    let authority = EffectiveManagedAuthority {
        tool_ceiling: ManagedServerToolCeiling::Readwrite,
        tool_root: Some(root),
    };
    let unsigned = observe_port_readiness_at(&config, None).await.unwrap();
    let PortReadiness::StatusUnreadable { public, cause } = unsigned else {
        panic!("without a User signer the private status is unread, not anonymous")
    };
    assert!(matches!(
        cause,
        gents_observe::client_runtime::HostedRuntimeStatusError::NoUserSigner
    ));
    assert!(validate_ready_runtime(&public, &authority, &home).is_err());
    assert!(server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .all(|request| !request.headers.contains_key("authorization")));
    let error = status_unreadable_error(&cause);
    assert_eq!(error.code, BridgeErrorCode::ClientNotRunning);

    let user =
        gents_store::identity::KeyIdentity::load_or_create(temp.path().join("user.key"), None)
            .unwrap();
    let user = user.client_signing_capability().unwrap();
    let signed = observe_port_readiness_at(&config, Some(&user))
        .await
        .unwrap();
    let PortReadiness::Ready(signed) = signed else {
        panic!("the User reads the runtime's private status")
    };
    validate_ready_runtime(&signed, &authority, &home).unwrap();
    let wrong_root = EffectiveManagedAuthority {
        tool_root: Some(temp.path().join("elsewhere")),
        ..authority.clone()
    };
    assert!(validate_ready_runtime(&signed, &wrong_root, &home).is_err());
    std::fs::remove_file(&key_path).unwrap();
    let PortReadiness::Ready(_) = observe_port_readiness_at(&config, Some(&user))
        .await
        .unwrap()
    else {
        panic!("the status read never depended on the node key")
    };
    assert!(!gents_store::identity::can_mint_defradb_bearer(&did));
    let count = server
        .received_requests()
        .await
        .unwrap()
        .iter()
        .filter(|request| request.headers.contains_key("authorization"))
        .count();
    std::fs::write(home.join("init.json"), r#"{"node_did":"did:key:foreign"}"#).unwrap();
    assert!(matches!(
        observe_port_readiness_at(&config, Some(&user))
            .await
            .unwrap(),
        PortReadiness::Foreign(_)
    ));
    assert_eq!(
        server
            .received_requests()
            .await
            .unwrap()
            .iter()
            .filter(|request| request.headers.contains_key("authorization"))
            .count(),
        count
    );
}

#[tokio::test]
async fn generated_fresh_startup_preserves_enrollment_authority() {
    use gents_store::client_journal::paths::DesktopPaths;

    for case in gents_lean_vocab::families::enrollment_pending_requests_startup::cases() {
        let (temp, state) = orchestration_state();
        let core = Arc::new(
            ClientRuntime::start_with_paths_and_options(
                DesktopPaths::from_root(temp.path().join("client")),
                crate::client_test_support::file_journal_options(),
            )
            .await
            .unwrap(),
        );
        let runtime = gents::client_test_support::ServedRuntimeHome::start().await;
        let access = runtime.user_access();
        let query = "{ NetworkEnrollmentRequest { _docID } NetworkEnrollmentDecision { _docID } NetworkAuthorizationRevision { _docID } }";
        let before = access.execute(query).await.unwrap();
        for name in [
            "NetworkEnrollmentRequest",
            "NetworkEnrollmentDecision",
            "NetworkAuthorizationRevision",
        ] {
            assert!(
                before["data"][name].as_array().unwrap().is_empty(),
                "{before}"
            );
        }
        start_running_managed_pairing(&state, Arc::clone(&core)).await;
        let after = access.execute(query).await.unwrap();
        case.check(
            gents_lean_vocab::families::enrollment_pending_requests_startup::StartupOutput {
                authority_unchanged: before["data"] == after["data"],
            },
        );
        drain_managed_runtime_pairing(&state).await;
        core.shutdown().await.unwrap();
        drop(temp);
    }
}

#[tokio::test]
async fn managed_readiness_after_desktop_enrollment_reads_the_private_status() {
    use crate::client_test_support::mock_server::matchers::{method, path};
    use crate::client_test_support::mock_server::{Mock, MockServer, Request, ResponseTemplate};
    use gents_protocol::runtime_connection::RuntimeConnection;
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;
    use gents_store::identity::NodeIdentity as _;
    use identity::Identity as _;

    let (temp, state) = orchestration_state();
    let home = temp.path().join("agent");
    let root = temp.path().join("workspace");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&root).unwrap();

    let desktop: DesktopPaths = state.policy.desktop_paths.clone();
    desktop.ensure_root_dirs().await.unwrap();
    let cli = desktop.cli_client();
    cli.ensure_root_dirs().await.unwrap();
    let admin = PrincipalIdentity::load_or_create(&cli).await.unwrap();
    let enrolled_key = PrincipalIdentity::load_or_create(&desktop).await.unwrap();
    assert_ne!(admin.did(), enrolled_key.did());

    let server = MockServer::start().await;
    let endpoint = url::Url::parse(&server.uri()).unwrap();
    let config = gents_service::server_host::ServerConfig {
        home: home.clone(),
        http_addr: "127.0.0.1".parse().unwrap(),
        http_port: endpoint.port().unwrap(),
    };
    let key_path = home.join("node.key");
    let did = gents_store::identity::load_or_create_file_identity(&key_path)
        .unwrap()
        .did()
        .unwrap()
        .to_string();
    let graphql = format!("{}/api/v0/graphql", server.uri());
    std::fs::write(
        home.join("init.json"),
        serde_json::json!({ "node_name":"Local", "node_did":did }).to_string(),
    )
    .unwrap();

    let connection = RuntimeConnection {
        node_did: did.clone(),
        label: "Local".into(),
        graphql: graphql.clone(),
        local_node_home: Some(home.to_string_lossy().into_owned()),
        access_request: None,
        access_state: None,
    };
    std::fs::write(
        desktop.runtime_directory_path(),
        serde_json::to_vec(&serde_json::json!({"connections": [connection]})).unwrap(),
    )
    .unwrap();

    let public = serde_json::json!({
        "client_authentication": {"kind":"local"}, "service":"gents", "version":env!("CARGO_PKG_VERSION"),
        "lifecycle":"ready", "node_did":did, "graphql":graphql,
    });
    Mock::given(method("GET"))
        .and(path("/status"))
        .respond_with(signed_public(public.clone(), &key_path))
        .with_priority(2)
        .mount(&server)
        .await;
    let mut private = public;
    private["tool_ceiling"] = "readwrite".into();
    private["tool_root"] = root.to_string_lossy().into_owned().into();
    let admin_did = admin.did().to_owned();
    Mock::given(method("GET"))
        .and(path("/status"))
        .and(move |request: &Request| {
            request
                .headers
                .get("authorization")
                .and_then(|value| value.to_str().ok())
                .and_then(|value| value.strip_prefix("Bearer "))
                .and_then(|token| identity::from_token(token.as_bytes()).ok())
                .and_then(|caller| caller.did().ok())
                .is_some_and(|caller| caller.to_string() == admin_did)
        })
        .respond_with(ResponseTemplate::new(200).set_body_json(private))
        .with_priority(1)
        .mount(&server)
        .await;

    let authority = EffectiveManagedAuthority {
        tool_ceiling: ManagedServerToolCeiling::Readwrite,
        tool_root: Some(root.clone()),
    };
    let user = user_status_signer(&state)
        .await
        .expect("the provisioned admin signs the relaunch read");
    assert_eq!(user.did(), admin.did());
    let PortReadiness::Ready(status) = observe_port_readiness_at(&config, Some(&user))
        .await
        .unwrap()
    else {
        panic!("the home's admin reads the private status after enrollment")
    };
    assert_eq!(
        status.effective_tool_ceiling,
        Some(ManagedServerToolCeiling::Readwrite)
    );
    assert_eq!(
        status.effective_tool_root.as_deref(),
        Some(root.to_string_lossy().as_ref())
    );
    validate_ready_runtime(&status, &authority, &home).unwrap();

    let enrolled_capability = enrolled_key.client_signing_capability().unwrap();
    let PortReadiness::Ready(unauthorized) =
        observe_port_readiness_at(&config, Some(&enrolled_capability))
            .await
            .unwrap()
    else {
        panic!("a refused private read answers with the public body, not a refusal")
    };
    assert_eq!(unauthorized.effective_tool_ceiling, None);
    assert_eq!(unauthorized.effective_tool_root, None);
    assert!(validate_ready_runtime(&unauthorized, &authority, &home).is_err());
}

#[tokio::test]
async fn desktop_owned_home_uses_desktop_principal_for_status_even_with_stale_cli_key() {
    use gents_store::client_journal::paths::DesktopPaths;
    use gents_store::client_journal::principal_identity::PrincipalIdentity;

    let (temp, state) = orchestration_state();
    let home = temp.path().join("agent");
    std::fs::create_dir_all(&home).unwrap();
    let desktop: DesktopPaths = state.policy.desktop_paths.clone();
    desktop.ensure_root_dirs().await.unwrap();
    let stale_cli = desktop.cli_client();
    stale_cli.ensure_root_dirs().await.unwrap();
    let stale = PrincipalIdentity::load_or_create(&stale_cli).await.unwrap();
    let owner = PrincipalIdentity::load_or_create(&desktop).await.unwrap();
    assert_ne!(stale.did(), owner.did());

    std::fs::write(
        home.join("init.json"),
        serde_json::json!({
            "node_name": "Mandrake",
            "node_did": "did:key:z6MkNode",
            "client_identity": desktop.root(),
        })
        .to_string(),
    )
    .unwrap();

    let signer = user_status_signer(&state)
        .await
        .expect("recorded desktop identity signs private status");
    assert_eq!(signer.did(), owner.did());
}

fn signed_public(
    public: serde_json::Value,
    key_path: &std::path::Path,
) -> impl crate::client_test_support::mock_server::Respond {
    let key = gents_store::identity::load_file_identity(key_path).unwrap();
    move |request: &crate::client_test_support::mock_server::Request| {
        use identity::FullIdentity as _;
        let did = public["node_did"].as_str().unwrap_or_default().to_owned();
        let mut status = gents_store::test_support::local_home_status_now(
            &did,
            &|payload| key.sign(payload).unwrap(),
            request.url.query(),
        );
        for (field, value) in public.as_object().into_iter().flatten() {
            status
                .as_object_mut()
                .unwrap()
                .entry(field.clone())
                .or_insert_with(|| value.clone());
        }
        crate::client_test_support::mock_server::ResponseTemplate::new(200).set_body_json(status)
    }
}
