use super::*;
use crate::test_support::scripted_backend::ScriptedBackend;

async fn oauth_backend_configuration(
    access: &gents_store::config_client::ConfigAccess,
    backend: &InferenceBackend,
) {
    gents_documents::write_inference_backend_document(
        access,
        backend,
        &crate::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
}

async fn oauth_backend_observation(
    access: &gents_store::config_client::ConfigAccess,
    runtime_access: &gents_store::config_client::ConfigAccess,
    backend: &InferenceBackend,
    status: &str,
) {
    oauth_backend_configuration(access, backend).await;
    crate::backends::registry::set_backend_probe_status_as(
        runtime_access,
        &backend.node_did,
        &backend.backend_id,
        status,
    )
    .await
    .unwrap();
}

fn claude_backend() -> InferenceBackend {
    let mut claude = backend(
        "claude",
        crate::clients::claude_subscription::DEFAULT_BACKEND_ENDPOINT.to_string(),
    );
    claude.provider_kind = crate::backends::provider::BackendProviderKind::ClaudeCliSubscription;
    claude.auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };
    claude
}

fn oauth_backend(
    kind: crate::backends::provider::BackendProviderKind,
    id: &str,
    endpoint: &str,
) -> InferenceBackend {
    let mut backend = backend(id, endpoint.to_string());
    backend.provider_kind = kind;
    backend.auth = gents_documents::BackendAuth::NodeOAuth { account_ref: None };
    backend
}

#[nuclei::test]
async fn scheduled_probe_requires_the_held_node_and_its_native_reader_grant() {
    use gents_store::identity::NodeIdentity;
    // No default agent: its fixture backend is also enabled on this node and
    // would make the runtime listing non-singular.
    let (db, user, user_access) = gents_documents::test_support::SignedHome::start(
        "health-runtime-owner",
        gents_store::node_extension::Extensions::none(),
    )
    .await
    .into_parts();
    let other = gents_store::test_support::TestStore::start(
        "health-foreign-owner",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let node = db.node.clone();
    let did = db.node_identity.did();
    let other_did = other.node_identity.did();
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    let mut configured = backend("runtime-probe", models.endpoint().to_owned());
    configured.node_did = did.to_owned();
    oauth_backend_configuration(&user_access, &configured).await;

    let visible = crate::backends::registry::list_enabled_backends_for_runtime(&node, did)
        .await
        .unwrap();
    assert_eq!(visible.len(), 1);
    assert_eq!(visible[0].backend_id, configured.backend_id);
    let doc = crate::backends::registry::capture_backend_document(&node, &configured)
        .await
        .unwrap();
    let published_with_reader = crate::backends::registry::set_backend_probe_status_for_connection(
        &node,
        &configured,
        &doc,
        "healthy",
        Utc::now(),
    )
    .await
    .is_ok();
    assert!(published_with_reader);
    let observation = user_access
        .transact_readonly("test.runtime_probe.observation", |txn| {
            Box::pin(async move {
                crate::backends::registry::lookup_backend_observation_in_txn(
                    txn,
                    did,
                    "runtime-probe",
                )
                .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observation.probe_status.as_deref(), Some("healthy"));
    assert!(
        crate::backends::registry::list_enabled_backends_for_runtime(&node, other_did)
            .await
            .is_err()
    );
    let health = BackendHealthMap::new();
    let outcome = run_backend_probe_cycle(
        node.clone(),
        &net::http::Client::new(gents_store::test_support::test_edge()),
        &health,
        &probe_options(),
        other_did,
    )
    .await;
    assert!(outcome.promotable.is_empty());
    assert!(health.get("runtime-probe").await.is_none());
    assert_eq!(models.recorded_requests().len(), 0);

    let escaped = gents_store::graphql::escape_graphql_string(did);
    let response = user_access
        .execute(&format!(
            r#"{{ Node(filter: {{node_did: {{_eq: "{escaped}"}}}}) {{_docID}} }}"#
        ))
        .await
        .unwrap();
    let rows = gents_protocol::graphql::graphql_rows_from_response(&response, "Node");
    let parent = rows[0]["_docID"].as_str().unwrap();
    gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(did).unwrap(),
    )
    .grant_node_permission(
        &identity::Did::new(user.did()).unwrap(),
        gents_store::config_client::NodePermission::DacRelationDelete,
    )
    .await
    .unwrap();
    user_access
        .delete_actor_relationship(
            "Node",
            parent,
            "runtime_reader",
            &identity::Did::new(did).unwrap(),
        )
        .await
        .unwrap();
    let runtime = identity::Did::new(did).unwrap();
    let usable = gents_store::config_client::ConfigAccess::local_as(node.clone(), runtime.clone())
        .transact_readonly("test.runtime_use.backend_node", |txn| {
            let (runtime, parent) = (&runtime, parent.to_owned());
            Box::pin(async move {
                Ok::<_, anyhow::Error>(
                    txn.runtime_may_use(runtime, "Node", std::slice::from_ref(&parent))
                        .await?,
                )
            })
        })
        .await
        .unwrap();
    assert_eq!(usable, vec![false]);
    let hosting_read = gents_store::config_client::ConfigAccess::local_as(
        node.clone(),
        identity::Did::new(did).unwrap(),
    )
    .execute("{ InferenceBackendMetadata { _docID } }")
    .await
    .unwrap();
    assert_eq!(
        hosting_read["data"]["InferenceBackendMetadata"]
            .as_array()
            .map(Vec::len),
        Some(0)
    );
    assert!(
        crate::backends::registry::list_enabled_backends_for_runtime(&node, did)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        crate::backends::registry::capture_backend_document(&node, &configured)
            .await
            .is_err()
    );
    let published_without_reader =
        crate::backends::registry::set_backend_probe_status_for_connection(
            &node,
            &configured,
            &doc,
            "healthy",
            Utc::now(),
        )
        .await
        .is_ok();
    for case in gents_lean_vocab::families::household_backend_probe_access::cases() {
        assert!(case.input.same_doc && case.input.same_connection && case.input.committed);
        let published = if case.input.native_read {
            published_with_reader
        } else {
            published_without_reader
        };
        case.check(published);
    }
    assert!(
        crate::backends::registry::record_model_catalog_for_document(
            &node,
            &configured,
            &doc,
            gents_documents::BackendModelCatalog {
                node_did: configured.catalog_scope().map(str::to_owned),
                observed_at: Utc::now().to_rfc3339(),
                models: vec![],
            },
        )
        .await
        .is_err()
    );
    assert_eq!(
        user_access
            .transact_readonly("test.runtime_probe.retained_observation", |txn| {
                Box::pin(async move {
                    crate::backends::registry::lookup_backend_observation_in_txn(
                        txn,
                        did,
                        "runtime-probe",
                    )
                    .await
                })
            })
            .await
            .unwrap()
            .unwrap()
            .probe_status
            .as_deref(),
        Some("healthy")
    );
    gents_store::config_client::ConfigAccess::local_as(node.clone(), did.parse().unwrap())
        .grant_node_permission(
            &user.did().parse().unwrap(),
            gents_store::config_client::NodePermission::DocumentDelete,
        )
        .await
        .unwrap();
    user_access
        .transact_write("test.probe.remove_backend", |txn| {
            let doc = &doc;
            Box::pin(async move {
                txn.delete_configuration_document("InferenceBackendMetadata", doc)
                    .await
            })
        })
        .await
        .unwrap();
    assert!(
        crate::backends::registry::list_enabled_backends_for_runtime(&node, did)
            .await
            .unwrap()
            .is_empty()
    );
    models.shutdown().await;
}

#[nuclei::test]
async fn oauth_kinds_probe_the_credential_document_fresh_is_healthy_and_promotes() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    seed_credential(
        &runtime_access,
        did,
        crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
        Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut claude = claude_backend();
    claude.node_did = did.to_string();
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    claude.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &claude, "unknown").await;
    let outcome = probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&claude),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    assert_eq!(outcome.promotable, vec!["claude".to_string()]);
    let snap = health_map.get("claude").await.expect("entry");
    assert_eq!(snap.state, BackendHealthState::Healthy);
    assert!(snap.last_error.is_none());
}

async fn toggled_models_server(
    available: Arc<std::sync::atomic::AtomicBool>,
) -> (String, nuclei::Task<()>) {
    let app = Router::new().route(
        "/v1/models",
        get(move || {
            let available = available.clone();
            async move {
                if available.load(Ordering::SeqCst) {
                    Ok(Json(serde_json::json!({"data": [{"id": "test-model"}]})))
                } else {
                    Err(axum::http::StatusCode::NOT_FOUND)
                }
            }
        }),
    );
    let (addr, server) = gents_store::test_support::spawn_test_router(app).await;
    let endpoint = format!("http://{addr}/v1");
    (endpoint, server)
}

#[nuclei::test]
async fn scheduled_oauth_probe_failure_records_a_bounded_reason_and_recovers() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    let mut claude = claude_backend();
    claude.node_did = did.to_owned();
    seed_credential(
        &runtime_access,
        &claude.node_did,
        crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
        Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let available = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (endpoint, server) = toggled_models_server(available.clone()).await;
    claude.endpoint = endpoint.clone();
    oauth_backend_configuration(&user_access, &claude).await;
    let health = BackendHealthMap::new();
    let mut schedule = ProbeSchedule::default();

    let before = Utc::now();
    let outcome = run_scheduled_backend_probe_cycle(
        node.clone(),
        &net::http::Client::new(gents_store::test_support::test_edge()),
        &health,
        &probe_options(),
        did,
        super::super::prober::CycleControl {
            schedule: Some((&mut schedule, true)),
            ..Default::default()
        },
    )
    .await;
    assert!(outcome.promotable.is_empty());
    let failed = health
        .get("claude")
        .await
        .expect("failed probe is observed");
    assert_modeled_probe(None, &failed, "probeFail");
    assert!(failed.last_probe_at >= before);
    let report = failed.probe_report();
    assert_eq!(report["state"], "degraded");
    let reason = report["last_error"].as_str().expect("failure reason");
    assert!(reason.contains("404"), "{reason}");
    assert!(reason.contains(&format!("{endpoint}/models")), "{reason}");
    assert!(!reason.contains("access-TEST"), "{reason}");
    assert!(reason.chars().count() <= MAX_PROBE_ERROR_CHARS + 3);

    available.store(true, Ordering::SeqCst);
    let outcome = run_scheduled_backend_probe_cycle(
        node.clone(),
        &net::http::Client::new(gents_store::test_support::test_edge()),
        &health,
        &probe_options(),
        did,
        super::super::prober::CycleControl {
            schedule: Some((&mut schedule, true)),
            ..Default::default()
        },
    )
    .await;
    assert_eq!(outcome.promotable, vec!["claude".to_string()]);
    let recovered = health.get("claude").await.unwrap();
    assert_modeled_probe(Some(&failed), &recovered, "probeSuccess");
    assert!(recovered.last_error.is_none());
    let observation = user_access
        .transact_readonly("test.health.observation", |txn| {
            let backend_id = &claude.backend_id;
            Box::pin(async move {
                crate::backends::registry::lookup_backend_observation_in_txn(txn, did, backend_id)
                    .await
            })
        })
        .await
        .unwrap()
        .unwrap();
    assert_eq!(observation.probe_status.as_deref(), Some("healthy"));
    assert!(observation.last_probe.is_some());
    server.abort();
    node.shutdown().await.expect("node shutdown");
}

#[test]
fn probe_errors_are_bounded_on_a_char_boundary() {
    let long = "é".repeat(MAX_PROBE_ERROR_CHARS * 2);
    let bounded = bounded_probe_error(long);
    assert_eq!(bounded.chars().count(), MAX_PROBE_ERROR_CHARS + 3);
    assert!(bounded.ends_with("..."));
    assert_eq!(bounded_probe_error("short".into()), "short");
}

#[nuclei::test]
async fn oauth_account_reference_is_probed_with_its_own_account() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth-account",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    let provider = crate::clients::xai_grok::XAI_OAUTH_PROVIDER;
    let account = crate::auth::credential::OAuthCredential {
        doc_id: None,
        credential_id: format!("{provider}:{did}:acct-b"),
        node_did: did.to_string(),
        provider: provider.to_string(),
        access_token: "access-TEST".into(),
        refresh_token: "refresh-TEST".into(),
        id_token: None,
        account_id: None,
        chatgpt_plan_type: None,
        is_fedramp: false,
        access_token_expires_at: Utc::now() + chrono::Duration::hours(8),
        last_refresh: Some(Utc::now()),
        enabled: true,
        account_ref: Some("acct-b".into()),
        connected_at: Some(Utc::now()),
        provider_account_key: None,
        label: None,
    };
    crate::auth::credential::upsert_oauth_credential(&node, &account)
        .await
        .expect("seed acct-b");
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut grok = oauth_backend(
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth,
        "grok",
        "https://cli-chat-proxy.grok.com/v1",
    );
    grok.node_did = did.to_string();
    grok.auth = gents_documents::BackendAuth::NodeOAuth {
        account_ref: Some("acct-b".into()),
    };
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    grok.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &grok, "unknown").await;
    let outcome = probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&grok),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    let snap = health_map.get("grok").await.expect("entry");
    assert_eq!(
        outcome.promotable,
        vec!["grok".to_string()],
        "{:?}",
        snap.last_error
    );
    assert_eq!(snap.state, BackendHealthState::Healthy);
}

#[nuclei::test]
async fn oauth_account_reference_without_its_row_is_not_probed() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    seed_credential(
        &runtime_access,
        did,
        crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut grok = oauth_backend(
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth,
        "grok",
        "https://cli-chat-proxy.grok.com/v1",
    );
    grok.node_did = did.to_string();
    grok.auth = gents_documents::BackendAuth::NodeOAuth {
        account_ref: Some("acct-b".into()),
    };
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    grok.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &grok, "unknown").await;
    let outcome = probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&grok),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    assert!(outcome.promotable.is_empty());
    let error = health_map
        .get("grok")
        .await
        .and_then(|snap| snap.last_error)
        .unwrap_or_default();
    let missing = crate::auth::credential::classify_oauth_auth_error(
        &crate::auth::credential::XAI_OAUTH_PRODUCT,
        did,
        crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        &crate::auth::credential::OAuthAuthProblem::Missing,
    );
    assert!(error.contains(&missing), "{error}");
}

#[nuclei::test]
async fn oauth_kinds_fresh_grok_credential_stays_healthy_and_promotes() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    seed_credential(
        &runtime_access,
        did,
        crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut grok = oauth_backend(
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth,
        "grok",
        "https://cli-chat-proxy.grok.com/v1",
    );
    grok.node_did = did.to_string();
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    grok.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &grok, "unknown").await;
    for _ in 0..3 {
        let outcome = probe_backends_cycle(
            &node,
            &client,
            std::slice::from_ref(&grok),
            Utc::now(),
            &health_map,
            &options,
            Some(OAuthProbeContext {
                node: node.clone(),
                node_did: did,
            }),
        )
        .await;
        assert!(outcome.flipped.is_empty());
        assert_eq!(outcome.promotable, vec!["grok".to_string()]);
        let snap = health_map.get("grok").await.expect("entry");
        assert_eq!(snap.state, BackendHealthState::Healthy);
        assert_eq!(snap.failure_count, 0);
        assert!(snap.last_error.is_none(), "{:?}", snap.last_error);
    }
    assert!(health_map.vetoed_backend_ids().await.is_empty());
}

#[nuclei::test]
async fn oauth_kinds_stale_credential_without_refresh_token_still_demotes_after_k() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    seed_credential_with_refresh_token(
        &runtime_access,
        did,
        crate::clients::xai_grok::XAI_OAUTH_PROVIDER,
        Utc::now() - chrono::Duration::minutes(1),
        "",
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut grok = oauth_backend(
        crate::backends::provider::BackendProviderKind::XaiGrokOAuth,
        "grok",
        "https://cli-chat-proxy.grok.com/v1",
    );
    grok.node_did = did.to_owned();
    oauth_backend_configuration(&user_access, &grok).await;
    for cycle in 1..=3u32 {
        let outcome = probe_backends_cycle(
            &node,
            &client,
            std::slice::from_ref(&grok),
            Utc::now(),
            &health_map,
            &options,
            Some(OAuthProbeContext {
                node: node.clone(),
                node_did: did,
            }),
        )
        .await;
        assert!(outcome.promotable.is_empty());
        let snap = health_map.get("grok").await.expect("entry");
        assert_eq!(snap.failure_count, cycle);
        let err = snap.last_error.clone().unwrap_or_default();
        assert!(err.contains("missing refresh_token"), "{err}");
        if cycle == 3 {
            assert_eq!(snap.state, BackendHealthState::Unhealthy);
        }
    }
}

fn claude_bearer_refreshing_at(
    node: &std::sync::Arc<defra_node::Node>,
    did: &str,
    url: &str,
) -> std::sync::Arc<crate::auth::credential::DbCredentialBearer> {
    bearer_refreshing_at(
        node,
        did,
        crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
        crate::auth::credential::OAuthRefreshKind::Claude,
        crate::auth::claude::CLAUDE_OAUTH_PRODUCT,
        url,
    )
}

#[nuclei::test]
async fn oauth_kinds_refresh_an_expired_credential_on_probe_and_recover() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    let provider = crate::auth::claude::CLAUDE_OAUTH_PROVIDER;
    seed_credential_with_refresh_token(
        &runtime_access,
        did,
        provider,
        Utc::now() - chrono::Duration::minutes(1),
        "refresh-TEST",
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut claude = claude_backend();
    claude.node_did = did.to_string();
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    claude.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &claude, "unknown").await;

    let (url, server) = one_shot_token_server(
        200,
        r#"{"access_token":"access-REFRESHED","refresh_token":"refresh-ROTATED","expires_in":28800}"#,
    )
    .await;
    let _bearer = claude_bearer_refreshing_at(&node, did, &url);
    let outcome = probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&claude),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    assert_eq!(
        outcome.promotable,
        vec!["claude".to_string()],
        "a probe whose credential owner refreshed the token must report the backend healthy"
    );
    let snap = health_map.get("claude").await.expect("entry");
    assert_eq!(snap.state, BackendHealthState::Healthy);
    assert_eq!(snap.failure_count, 0);
    assert!(snap.last_error.is_none(), "{:?}", snap.last_error);
    assert_eq!(
        models
            .recorded_requests()
            .iter()
            .rev()
            .find_map(|request| request.headers.get("authorization").cloned())
            .as_deref(),
        Some("Bearer access-REFRESHED"),
        "discovery must send the token the credential owner resolved, not the stale row"
    );
    let refresh_request = nuclei::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the probe refreshes through the token endpoint");
    assert!(
        refresh_request.contains("refresh-TEST"),
        "the refresh must present the stored refresh token: {refresh_request}"
    );
    let stored = crate::auth::credential::test_support::lookup_oauth_credential_by_id(
        &node,
        &crate::auth::credential::oauth_credential_id(did, provider),
    )
    .await
    .expect("lookup stored credential")
    .expect("stored credential row");
    assert_eq!(
        stored.access_token, "access-REFRESHED",
        "the credential owner must persist the refreshed access token"
    );
    assert_eq!(
        stored.refresh_token, "refresh-ROTATED",
        "the credential owner must persist the rotated refresh token"
    );
    models.shutdown().await;
}

#[nuclei::test]
async fn a_hung_token_endpoint_does_not_stall_the_next_backend_probe() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    let provider = crate::auth::claude::CLAUDE_OAUTH_PROVIDER;
    seed_credential_with_refresh_token(
        &runtime_access,
        did,
        provider,
        Utc::now() - chrono::Duration::minutes(1),
        "refresh-TEST",
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    let mut claude = claude_backend();
    claude.node_did = did.to_string();
    claude.endpoint = models.endpoint().to_owned();
    let mut next = backend("next", models.endpoint().to_owned());
    next.node_did = did.to_string();
    oauth_backend_observation(&user_access, &runtime_access, &claude, "unknown").await;
    oauth_backend_observation(&user_access, &runtime_access, &next, "unknown").await;

    let (received_tx, _received) = oneshot::channel();
    let (_never_release, release_rx) = oneshot::channel();
    let (url, _server) = crate::auth::credential::test_support::gated_token_server(
        200,
        r#"{"access_token":"access-REFRESHED","expires_in":28800}"#,
        Some((received_tx, release_rx)),
    )
    .await;
    let _bearer = claude_bearer_refreshing_at(&node, did, &url);
    let outcome = nuclei::time::timeout(
        Duration::from_secs(30),
        probe_backends_cycle(
            &node,
            &client,
            &[claude.clone(), next.clone()],
            Utc::now(),
            &health_map,
            &options,
            Some(OAuthProbeContext {
                node: node.clone(),
                node_did: did,
            }),
        ),
    )
    .await
    .expect("a token endpoint that never answers must not stall the probe cycle");
    assert_eq!(outcome.promotable, vec!["next".to_string()]);
    let claude_health = health_map.get("claude").await.expect("claude entry");
    assert_eq!(claude_health.failure_count, 1);
    assert!(
        claude_health
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("timed out")),
        "{:?}",
        claude_health.last_error
    );
    assert_eq!(
        health_map.get("next").await.expect("next entry").state,
        BackendHealthState::Healthy
    );
    models.shutdown().await;
}

#[nuclei::test]
async fn oauth_kinds_missing_credential_fails_with_login_hint() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-missing",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut codex = oauth_backend(
        crate::backends::provider::BackendProviderKind::ChatGptCodex,
        "codex",
        "https://chatgpt.com/backend-api/codex",
    );
    codex.node_did = did.to_owned();
    oauth_backend_configuration(&user_access, &codex).await;
    probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&codex),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    let snap = health_map.get("codex").await.expect("entry");
    assert_eq!(snap.state, BackendHealthState::CredentialsRequired);
    assert!(snap
        .last_error
        .clone()
        .unwrap_or_default()
        .contains(&format!("gents accounts login codex --node-did {did}")));
}

#[nuclei::test]
async fn subscription_probe_preserves_typed_refresh_rejections() {
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    for (provider, kind, forbidden_event) in [
        (
            crate::auth::claude::CLAUDE_OAUTH_PROVIDER,
            crate::backends::provider::BackendProviderKind::ClaudeCliSubscription,
            "subscriptionNotEntitled",
        ),
        (
            crate::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER,
            crate::backends::provider::BackendProviderKind::ChatGptCodex,
            "probeFail",
        ),
    ] {
        for (status, body, event) in [
            (401, r#"{"error":"invalid_grant"}"#, "credentialsRejected"),
            (400, r#"{"error":"invalid_grant"}"#, "credentialsRejected"),
            (403, r#"{"error":"forbidden"}"#, forbidden_event),
            (500, r#"{"error":"unavailable"}"#, "probeFail"),
        ] {
            let signed_home = gents_documents::test_support::SignedHome::start(
                "health-rejection",
                gents_store::node_extension::Extensions::none(),
            )
            .await;
            let _binding = crate::test_support::default_agent(&signed_home).await;
            let (db, _user, user_access) = signed_home.into_parts();
            let node = db.node.clone();
            let did = db.node_identity.did().to_owned();
            let runtime_access =
                crate::auth::credential::runtime_credential_access(&node, &did).unwrap();
            seed_credential(
                &runtime_access,
                &did,
                provider,
                Utc::now() - chrono::Duration::minutes(1),
            )
            .await;
            let mut backend = oauth_backend(kind, provider, models.endpoint());
            backend.node_did = did.clone();
            oauth_backend_configuration(&user_access, &backend).await;
            let (url, server) = one_shot_token_server(status, body).await;
            let _bearer = bearer_refreshing_at(
                &node,
                &did,
                provider,
                crate::backends::health::oauth::oauth_refresh_kind(kind),
                crate::backends::health::oauth::oauth_product(kind),
                &url,
            );
            let health = BackendHealthMap::new();
            let outcome = probe_backends_cycle(
                &node,
                &net::http::Client::new(gents_store::test_support::test_edge()),
                &[backend],
                Utc::now(),
                &health,
                &probe_options(),
                Some(OAuthProbeContext {
                    node: node.clone(),
                    node_did: &did,
                }),
            )
            .await;
            server.join().await.unwrap();
            let snapshot = health.get(provider).await.unwrap();
            assert_modeled_probe(None, &snapshot, event);
            assert_eq!(!outcome.flipped.is_empty(), snapshot.state.blocks_routing());
            assert_eq!(
                models.recorded_requests().len(),
                0,
                "a failed credential resolution must not call discovery"
            );
            let error = snapshot.last_error.as_deref().unwrap();
            assert!(!error.contains("refresh-TEST") && !error.contains("access-TEST"));
            node.shutdown().await.expect("node shutdown");
        }
    }
    models.shutdown().await;
}

/// A Claude gateway signed in with `gents accounts login claude-gateway` carries node
/// OAuth credentials, so the probe must select its stored account and map it to
/// the gateway refresh kind and product rather than the subscription's.
#[nuclei::test]
async fn a_gateway_node_oauth_backend_probes_its_stored_gateway_account() {
    let signed_home = gents_documents::test_support::SignedHome::start(
        "health-oauth",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    let _binding = crate::test_support::default_agent(&signed_home).await;
    let (db, _user, user_access) = signed_home.into_parts();
    let node = db.node.clone();
    let did = db.node_identity.did();
    let runtime_access = crate::auth::credential::runtime_credential_access(&node, did).unwrap();
    seed_credential(
        &runtime_access,
        did,
        crate::claude_gateway_login::CLAUDE_GATEWAY_PROVIDER,
        Utc::now() + chrono::Duration::hours(8),
    )
    .await;
    let (options, client, health_map) = (
        probe_options(),
        net::http::Client::new(gents_store::test_support::test_edge()),
        BackendHealthMap::new(),
    );
    let mut gateway = oauth_backend(
        crate::backends::provider::BackendProviderKind::ClaudeGateway,
        "gateway",
        "https://gw.example",
    );
    gateway.node_did = did.to_string();
    let models = ScriptedBackend::start("test-model", Vec::new()).unwrap();
    gateway.endpoint = models.endpoint().to_owned();
    oauth_backend_observation(&user_access, &runtime_access, &gateway, "unknown").await;
    let outcome = probe_backends_cycle(
        &node,
        &client,
        std::slice::from_ref(&gateway),
        Utc::now(),
        &health_map,
        &options,
        Some(OAuthProbeContext {
            node: node.clone(),
            node_did: did,
        }),
    )
    .await;
    let snap = health_map.get("gateway").await.expect("entry");
    assert_eq!(
        outcome.promotable,
        vec!["gateway".to_string()],
        "{:?}",
        snap.last_error
    );
    assert_eq!(snap.state, BackendHealthState::Healthy);
    assert!(snap.last_error.is_none(), "{:?}", snap.last_error);
}

/// The gateway kind maps to the gateway refresh kind and product, so a probe
/// never falls through the helper's `unreachable!` arm.
#[test]
fn a_gateway_backend_maps_to_the_gateway_refresh_kind_and_product() {
    use crate::backends::health::oauth::{oauth_product, oauth_refresh_kind};
    use crate::backends::provider::BackendProviderKind;
    assert_eq!(
        oauth_refresh_kind(BackendProviderKind::ClaudeGateway),
        crate::auth::credential::OAuthRefreshKind::Gateway
    );
    assert_eq!(
        oauth_product(BackendProviderKind::ClaudeGateway),
        crate::claude_gateway_login::CLAUDE_GATEWAY_PRODUCT
    );
}

#[nuclei::test]
async fn recorded_measurements_match_the_lean_model() {
    let node = test_node().await;
    let account = |revision: u64| {
        let mut backend = claude_backend();
        backend.auth = gents_documents::BackendAuth::NodeOAuth {
            account_ref: Some(format!("account-{revision}")),
        };
        backend
    };
    for case in gents_lean_vocab::families::backend_health_retention_measurement::cases::<
        String,
        BackendHealthState,
    >() {
        let backend = account(case.input.revision);
        let health = BackendHealthMap::new();
        let options = BackendProberOptions {
            failure_threshold_k: u32::try_from(case.input.threshold_k).unwrap(),
            ..probe_options()
        };
        if let Some(prior) = &case.input.prior {
            health
                .set_entry(
                    backend.backend_id.clone(),
                    BackendHealthEntry {
                        state: prior.state,
                        failure_count: u32::try_from(prior.failure_count).unwrap(),
                        last_probe_at: Utc::now(),
                        last_error: None,
                        configuration_fingerprint: prior
                            .revision
                            .map(|revision| probe_configuration_fingerprint(&account(revision))),
                        credential_id: None,
                    },
                )
                .await;
        }
        let prior_state_for = health
            .get(&backend.backend_id)
            .await
            .and_then(|snapshot| snapshot.state_for(&backend));
        let event = match case.input.event.as_str() {
            "probe_success" => ProbeEvent::ProbeSuccess,
            "probe_fail" => ProbeEvent::ProbeFail,
            "credentials_rejected" => ProbeEvent::CredentialsRejected,
            "subscription_not_entitled" => ProbeEvent::SubscriptionNotEntitled,
            other => panic!("unmodelled probe event {other}"),
        };
        let mut outcome = ProbeCycleOutcome::default();
        record_probe_event(
            &node,
            &backend,
            event,
            None,
            None,
            ProbeEnv {
                now: Utc::now(),
                health_map: &health,
                options: &options,
                cancel: None,
                progress: None,
            },
            &mut outcome,
        )
        .await;
        let next = health.get(&backend.backend_id).await.unwrap();
        case.check(
            gents_lean_vocab::families::backend_health_retention_measurement::MeasurementOutput {
                state: next.state,
                failure_count: u64::from(next.failure_count),
                flipped: outcome.flipped.contains(&backend.backend_id),
                prior_state_for,
                next_state_for: next.state_for(&backend),
            },
        );
    }
    node.shutdown().await.expect("node shutdown");
}
