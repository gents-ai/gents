use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use anyhow::{Context, Result};
use gents_documents::InferenceBackend;
use gents_store::config_client::ConfigAccess;
use serde_json::{json, Value};

use crate::shared::ConfigExportBundle;

pub(super) async fn diagnose_backends(
    access: &ConfigAccess,
    bundle: &ConfigExportBundle,
    accounts: &[gents_inference::auth::credential::AccountSummary],
    runtime_probes: &BTreeMap<String, Value>,
) -> Vec<Value> {
    let mut models = BTreeMap::<&str, BTreeSet<&str>>::new();
    for profile in &bundle.config.inference_profiles {
        models
            .entry(&profile.backend_id)
            .or_default()
            .insert(&profile.model_name);
    }
    let mut reports = Vec::new();
    for backend in &bundle.config.inference_backends {
        let required = models
            .remove(backend.backend_id.as_str())
            .unwrap_or_default();
        let runtime_probe = runtime_probes
            .get(backend.backend_id.as_str())
            .filter(|probe| {
                gents_inference::backends::health::probe_matches_backend(backend, probe)
            });
        let result = backend_check(access, backend, &required, runtime_probe).await;
        let mut report = json!({
            "backend_id": backend.backend_id,
            "provider_kind": backend.provider_kind.as_str(),
            "endpoint": backend.endpoint,
            "enabled": backend.enabled,
            "required_models": required,
            "ok": result.is_ok(),
        });
        if let Some(account) = account_field(backend, accounts) {
            report["account"] = account;
        }
        match result {
            Ok(details) => report
                .as_object_mut()
                .unwrap()
                .extend(details.as_object().unwrap().clone()),
            Err(error) => {
                if let Some(state) =
                    runtime_probe_state(runtime_probe).filter(|state| state.blocks_routing())
                {
                    report["probe_status"] = Value::String(state.as_str().to_owned());
                }
                report["error"] =
                    Value::String(with_runtime_probe_reason(error.to_string(), runtime_probe));
            }
        }
        if let Some(probe) = runtime_probe {
            report["runtime_probe"] = probe.clone();
        }
        let observation =
            crate::shared::load_backend_observation(access, &backend.node_did, &backend.backend_id)
                .await
                .ok();
        let warnings = bundle
            .config
            .inference_profiles
            .iter()
            .filter(|profile| profile.backend_id == backend.backend_id)
            .filter_map(|profile| {
                gents_inference::resolved::unsent_reasoning_effort(
                    backend,
                    profile,
                    observation.as_ref(),
                )
                .map(|unsent| unsent.to_string())
            })
            .collect::<Vec<_>>();
        if !warnings.is_empty() {
            report["warnings"] = json!(warnings);
        }
        reports.push(report);
    }
    for (backend_id, required) in models {
        reports.push(json!({"backend_id": backend_id, "ok": false,
            "required_models": required, "error": "referenced backend is missing"}));
    }
    reports.sort_by(|a, b| a["backend_id"].as_str().cmp(&b["backend_id"].as_str()));
    reports
}

fn runtime_probe_state(
    runtime_probe: Option<&Value>,
) -> Option<gents_inference::backends::health::BackendHealthState> {
    runtime_probe
        .and_then(|probe| probe.get("state"))
        .and_then(|state| serde_json::from_value(state.clone()).ok())
}

async fn backend_check(
    access: &ConfigAccess,
    backend: &InferenceBackend,
    required: &BTreeSet<&str>,
    runtime_probe: Option<&Value>,
) -> Result<Value> {
    backend.validate()?;
    let observation =
        crate::shared::load_backend_observation(access, &backend.node_did, &backend.backend_id)
            .await?;
    let oauth = backend.auth.uses_node_oauth();
    let probe_status = observation.probe_status.as_deref().unwrap_or("unknown");
    let offline_unprobed =
        matches!(access, ConfigAccess::Local(_)) && probe_status == "unknown" && !oauth;
    anyhow::ensure!(
        if offline_unprobed {
            backend.enabled
        } else {
            gents_inference::admission::document_configured_from_fields(
                backend.enabled,
                probe_status,
            )
        },
        "backend is disabled or has no healthy probe observation"
    );
    if let Some(state) = runtime_probe_state(runtime_probe) {
        anyhow::ensure!(
            !state.blocks_routing(),
            "runtime probe reports backend unavailable ({})",
            state.as_str()
        );
    }
    if oauth {
        return Ok(json!({"probe_status": observation.probe_status,
            "note": OAUTH_CREDENTIAL_DISCOVERY_NOTE, "discovered_models": []}));
    }
    if matches!(
        &backend.auth,
        gents_documents::BackendAuth::Credential { .. }
    ) {
        let discovered = if access.local_node().is_some() {
            anyhow::ensure!(
                access.actor_did().is_some(),
                "runtime credential diagnosis requires an authenticated actor"
            );
            gents_inference::backends::registry::discover_runtime_backend_models(access, backend)
                .await?
        } else {
            observation
                .catalog_for(None)?
                .context("runtime credential discovery is unavailable and no catalog is recorded")?
                .models
                .clone()
        };
        let names = discovered
            .iter()
            .map(|model| model.model_name.as_str())
            .collect::<BTreeSet<_>>();
        let missing = required.difference(&names).copied().collect::<Vec<_>>();
        anyhow::ensure!(
            missing.is_empty(),
            "backend is missing required models: {}",
            missing.join(", ")
        );
        return Ok(
            json!({"probe_status": observation.probe_status, "discovered_models": names,
            "note": "Private credentials are resolved only by the runtime; remote diagnosis uses its recorded catalog."}),
        );
    }
    let client = gents_protocol::graphql::http_client_builder()?
        .no_redirect()
        .connect_timeout(Duration::from_secs(
            backend.effective_connect_timeout_secs() as u64,
        ))
        .timeout(Duration::from_secs(
            backend.effective_discovery_timeout_secs() as u64,
        ))
        .build()
        .context("building backend discovery client")?;
    let key = backend.auth.resolve_api_key()?;
    let discovered = gents_inference::backends::provider::discover_models(
        &client,
        backend.provider_kind,
        &backend.endpoint,
        key.as_deref(),
        None,
        backend.client_version.as_deref(),
    )
    .await
    .context("backend model discovery failed")?;
    let names = discovered
        .iter()
        .map(|model| model.model_name.as_str())
        .collect::<BTreeSet<_>>();
    let missing = required.difference(&names).copied().collect::<Vec<_>>();
    anyhow::ensure!(
        missing.is_empty(),
        "backend is missing required models: {}",
        missing.join(", ")
    );
    Ok(json!({"probe_status": observation.probe_status, "discovered_models": names, "error": null}))
}

fn with_runtime_probe_reason(message: String, runtime_probe: Option<&Value>) -> String {
    let Some(probe) = runtime_probe else {
        return message;
    };
    let Some(reason) = probe.get("last_error").and_then(Value::as_str) else {
        return message;
    };
    let field = |name: &str| probe.get(name).and_then(Value::as_str).unwrap_or("unknown");
    format!(
        "{message}; last runtime probe ({} at {}): {reason}",
        field("state"),
        field("last_probe_at"),
    )
}

fn account_field(
    backend: &InferenceBackend,
    accounts: &[gents_inference::auth::credential::AccountSummary],
) -> Option<Value> {
    gents_inference::auth::credential::backend_account(backend, accounts)
        .map(|account| account.map_or(Value::Null, |account| json!(account.label)))
}

const OAUTH_CREDENTIAL_DISCOVERY_NOTE: &str =
    "OAuth credential backend: diagnose uses the runtime probe; use config backend discover-models for explicit discovery";

#[cfg(test)]
mod tests {
    use super::*;
    use gents_documents::BackendAuth;
    use std::sync::Arc;

    const OWNER: &str = gents_session::test_support::lineage_fixtures::FIXTURE_DID;

    async fn seed_backend(access: &ConfigAccess, backend: &InferenceBackend, status: Option<&str>) {
        gents_host::test_support::publish_test_node_as(
            access.local_node().unwrap(),
            &backend.node_did,
        )
        .await;
        gents_documents::write_inference_backend_document(
            access,
            backend,
            &gents_inference::resolved::ProviderProfilePolicy,
        )
        .await
        .unwrap();
        if let Some(status) = status {
            gents_inference::backends::registry::set_backend_probe_status_as(
                access,
                &backend.node_did,
                &backend.backend_id,
                status,
            )
            .await
            .unwrap();
        }
    }

    #[nuclei::test]
    async fn enabled_backend_is_diagnosed_by_discovery_without_runtime_probe() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let calls = Arc::new(AtomicUsize::new(0));
        let app = axum::Router::new().route(
            "/v1/models",
            axum::routing::get({
                let calls = calls.clone();
                move || {
                    let calls = calls.clone();
                    async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        axum::Json(json!({"data":[{"id":"local-model"}]}))
                    }
                }
            }),
        );
        let (address, server) = gents_store::test_support::spawn_test_router(app).await;
        let node = Arc::new(
            gents_host::test_support::fixture_node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let backend: InferenceBackend = serde_json::from_value(json!({
            "node_did":OWNER, "backend_id":"offline-backend", "name":"Local",
            "provider_kind":"OpenAiCompatible", "endpoint":format!("http://{address}/v1"),
            "auth":{"kind":"unauthenticated"}, "enabled":true,
        }))
        .unwrap();
        let access = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
        seed_backend(&access, &backend, Some("unknown")).await;
        let report = backend_check(&access, &backend, &BTreeSet::from(["local-model"]), None)
            .await
            .unwrap();
        assert_eq!(report["probe_status"], "unknown");
        assert_eq!(report["discovered_models"], json!(["local-model"]));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let observed = crate::shared::load_backend_observation(
            &access,
            &backend.node_did,
            &backend.backend_id,
        )
        .await
        .unwrap();
        assert_eq!(observed.probe_status.as_deref(), Some("unknown"));
        let mut disabled = backend.clone();
        disabled.enabled = false;
        assert!(backend_check(&access, &disabled, &BTreeSet::new(), None)
            .await
            .is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        server.abort();
        let _ = server.join().await;
        assert!(
            backend_check(&access, &backend, &BTreeSet::from(["local-model"]), None)
                .await
                .is_err()
        );
        gents_inference::backends::registry::set_backend_probe_status_as(
            &access,
            &backend.node_did,
            &backend.backend_id,
            "unhealthy",
        )
        .await
        .unwrap();
        let error = backend_check(&access, &backend, &BTreeSet::new(), None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("no healthy probe observation"));
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn oauth_backend_uses_exact_owner_observation_without_discovery() {
        use gents_documents::apply_desired_state_plan;
        use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
        let client = gents_host::test_support::ClientHome::new().await;
        let owner = client.node_did().to_owned();
        let peer_dir = tempfile::tempdir().unwrap();
        let peer = gents_store::identity::KeyIdentity::load_or_create(
            peer_dir.path().join("peer.key"),
            None,
        )
        .unwrap();
        let foreign = gents_store::identity::NodeIdentity::did(&peer).to_owned();
        let backend: InferenceBackend = serde_json::from_value(json!({
            "node_did": owner, "backend_id": "claude-max", "name": "Claude",
            "provider_kind": "ClaudeCliSubscription", "endpoint": "claude-cli://subscription",
            "auth": BackendAuth::NodeOAuth { account_ref: None },
        }))
        .unwrap();
        let access = client.access.clone();
        let node = json!({"node_did": foreign});
        let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
            collection: gents_store::collection::Collection::Node,
            add: node.clone(),
            update: node,
        }])
        .unwrap();
        access
            .transact_write("test.diagnose.foreign_node", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                })
            })
            .await
            .unwrap();
        for (owner, status) in [(owner.as_str(), "healthy"), (foreign.as_str(), "unhealthy")] {
            let mut value = backend.clone();
            value.node_did = owner.to_owned();
            gents_documents::write_inference_backend_document(
                &access,
                &value,
                &gents_inference::resolved::ProviderProfilePolicy,
            )
            .await
            .unwrap();
            gents_inference::backends::registry::set_backend_probe_status_as(
                &access,
                &value.node_did,
                &value.backend_id,
                status,
            )
            .await
            .unwrap();
        }
        let report = backend_check(
            &access,
            &backend,
            &BTreeSet::from(["claude-sonnet-5"]),
            None,
        )
        .await
        .unwrap();
        assert_eq!(report["note"], OAUTH_CREDENTIAL_DISCOVERY_NOTE);
        assert_eq!(report["discovered_models"], json!([]));
        let mut missing = backend.clone();
        missing.node_did = "did:key:missing".into();
        assert!(backend_check(&access, &missing, &BTreeSet::new(), None)
            .await
            .is_err());
    }

    #[nuclei::test]
    async fn unprobed_oauth_backend_reports_the_runtime_probe_reason() {
        let owner = OWNER;
        let node = Arc::new(
            gents_host::test_support::fixture_node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let backend = json!({
            "node_did": owner, "backend_id": "claude-max", "name": "Claude",
            "provider_kind": "ClaudeCliSubscription", "endpoint": "https://api.anthropic.com",
            "auth": BackendAuth::NodeOAuth { account_ref: None }, "enabled": true,
        });
        let access = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
        let backend_doc: InferenceBackend = serde_json::from_value(backend.clone()).unwrap();
        seed_backend(&access, &backend_doc, None).await;
        let bundle: ConfigExportBundle = serde_json::from_value(json!({
            "format": "test", "node_did": owner, "exported_at": "2026-01-01T00:00:00Z",
            "access_mode": "local", "node": {"node_did": owner},
            "inference_backends": [backend],
        }))
        .unwrap();
        let reason =
            "Claude CLI subscription model discovery failed at https://api.anthropic.com/models: 404 ";
        let probe = json!({
            "backend_id": "claude-max", "state": "degraded", "failure_count": 1,
            "last_probe_at": "2026-10-29T00:00:00+00:00", "last_error": reason,
        });
        let probes = BTreeMap::from([("claude-max".to_string(), probe.clone())]);
        let reports = diagnose_backends(&access, &bundle, &[], &probes).await;
        assert_eq!(reports[0]["ok"], false);
        assert_eq!(reports[0]["runtime_probe"], probe);
        let error = reports[0]["error"].as_str().unwrap();
        assert!(error.contains("no healthy probe observation"), "{error}");
        assert!(
            error.contains("last runtime probe (degraded at 2026-10-29T00:00:00+00:00)"),
            "{error}"
        );
        assert!(error.contains(reason), "{error}");

        let reports = diagnose_backends(&access, &bundle, &[], &BTreeMap::new()).await;
        assert!(reports[0].get("runtime_probe").is_none());
        assert_eq!(
            reports[0]["error"],
            "backend is disabled or has no healthy probe observation"
        );
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn oauth_backend_with_healthy_doc_fails_when_runtime_probe_requires_credentials() {
        let owner = OWNER;
        let node = Arc::new(
            gents_host::test_support::fixture_node_builder()
                .build()
                .await
                .unwrap(),
        );
        gents_store::schema::ensure_runtime_schemas(&node)
            .await
            .unwrap();
        let backend = json!({
            "node_did": owner, "backend_id": "claude-max", "name": "Claude",
            "provider_kind": "ClaudeCliSubscription", "endpoint": "https://api.anthropic.com",
            "auth": BackendAuth::NodeOAuth { account_ref: None }, "enabled": true,
        });
        let access = ConfigAccess::local_as(node.clone(), ::identity::Did::new(OWNER).unwrap());
        let backend_doc: InferenceBackend = serde_json::from_value(backend.clone()).unwrap();
        seed_backend(&access, &backend_doc, Some("healthy")).await;
        let bundle: ConfigExportBundle = serde_json::from_value(json!({
            "format": "test", "node_did": owner, "exported_at": "2026-01-01T00:00:00Z",
            "access_mode": "local", "node": {"node_did": owner},
            "inference_backends": [backend],
        }))
        .unwrap();
        let probe = json!({
            "backend_id": "claude-max",
            "state": "credentials_required",
            "failure_count": 42,
            "last_probe_at": "2026-10-29T00:00:00+00:00",
            "last_error": "OAuth refresh token expired or revoked",
        });
        let probes = BTreeMap::from([("claude-max".to_string(), probe.clone())]);
        let reports = diagnose_backends(&access, &bundle, &[], &probes).await;
        assert_eq!(reports[0]["ok"], false);
        assert_eq!(reports[0]["probe_status"], "credentials_required");
        assert_eq!(reports[0]["runtime_probe"], probe);
        let error = reports[0]["error"].as_str().unwrap();
        assert!(error.contains("credentials_required"), "{error}");
        assert!(
            error.contains("OAuth refresh token expired or revoked"),
            "{error}"
        );
        node.shutdown().await.expect("node shutdown");
    }

    #[nuclei::test]
    async fn diagnose_reports_an_xai_effort_that_will_not_be_sent() {
        let (access, owner) = gents_host::test_support::seed_unsent_xai_effort().await;
        let owner = owner.as_str();
        let mut backend = gents_host::test_support::xai_effort_backend(owner);
        let object = backend.as_object_mut().unwrap();
        object.remove("catalogs");
        object.remove("probe_status");
        let bundle: ConfigExportBundle = serde_json::from_value(json!({
            "format": "test", "node_did": owner, "exported_at": "2026-01-01T00:00:00Z",
            "access_mode": "local", "node": {"node_did": owner},
            "inference_backends": [backend],
            "inference_profiles": [gents_host::test_support::xai_effort_profile(owner)],
        }))
        .unwrap();
        let reports = diagnose_backends(&access, &bundle, &[], &BTreeMap::new()).await;
        let warnings = reports[0]["warnings"].as_array().expect("warnings");
        assert_eq!(warnings.len(), 1, "{reports:#?}");
        assert!(
            warnings[0].as_str().unwrap().contains("profile grok"),
            "{warnings:?}"
        );
    }
}
