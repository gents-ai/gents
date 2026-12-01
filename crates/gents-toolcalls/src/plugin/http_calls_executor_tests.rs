use std::sync::Arc;
use std::time::Duration;

use gents_pack::plugin::http_test_server::Server;
use gents_pack::plugin::store;
use gents_pack::plugin::PluginVerdict;
use serde_json::{json, Value};

use crate::plugin::executor::PluginExecutor;
use crate::test_support::doubles::FixedModelResolver;
use gents_pack::plugin::test_fixtures::{asking_plugin_wat, installed_plugin};

fn installed_asking(
    requests: Value,
    on_cancel: Option<Value>,
    net: Value,
    grant: bool,
) -> (tempfile::TempDir, store::InstalledPlugin) {
    let mut canned = json!({"http_calls": {"requests": requests, "state": {"step": 1}}});
    if let Some(on_cancel) = on_cancel {
        canned["http_calls"]["on_cancel"] = on_cancel;
    }
    let (home, mut record) = installed_plugin(
        &asking_plugin_wat("http_calls", "http_results", &canned, false),
        None,
    );
    record.declaration.manifold = Some(
        json!({"fs": "None", "net": net, "env": "None", "crypto": false, "child_process": false}),
    );
    record.granted = if grant {
        store::grant_on_install(home.path(), &record.namespace, &record.declaration, true).unwrap()
    } else {
        None
    };
    store::write_record(home.path(), &record).unwrap();
    (home, record)
}

#[tokio::test]
async fn an_allow_listed_request_reaches_the_server_only_when_granted() {
    let server = Server::start().await;
    let requests = json!([{"id": "a", "url": server.url("hello")}]);
    let net = json!({"OutboundHttp": [server.literal()]});

    let (home, record) = installed_asking(requests.clone(), None, net.clone(), true);
    let executor = PluginExecutor::new(Some(home.path().to_owned()));
    let call = executor
        .call(
            &record,
            json!({"n": 1}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert_eq!(
        call.outcome.verdict,
        PluginVerdict::Success,
        "{}",
        call.outcome.diagnostics
    );
    let answer = &call.outcome.output["http_results"]["a"];
    assert_eq!(answer["status"], 200, "{answer}");
    assert_eq!(answer["body"], "hello");
    assert_eq!(answer["headers"]["x-served"], "yes");
    assert_eq!(call.outcome.output["state"], json!({"step": 1}));
    assert_eq!(call.outcome.output["n"], 1);
    assert_eq!(server.hits(), ["hello"]);

    let (home, record) = installed_asking(requests, None, net, false);
    let call = PluginExecutor::new(Some(home.path().to_owned()))
        .call(
            &record,
            json!({"n": 1}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert_eq!(call.outcome.verdict, PluginVerdict::Success);
    assert_eq!(call.outcome.output, json!({"n": 1}));
    assert_eq!(server.hits(), ["hello"]);
}

#[test]
fn granting_a_network_allow_list_needs_grant_authority() {
    let (home, record) = installed_asking(
        json!([]),
        None,
        json!({"OutboundHttp": ["api.example.com"]}),
        false,
    );
    let error = store::grant_on_install(home.path(), &record.namespace, &record.declaration, false)
        .unwrap_err();
    let error = format!("{error:#}");
    assert!(
        error.contains("HTTP to api.example.com") && error.contains("--grant-authority"),
        "{error}"
    );
}

#[tokio::test]
async fn a_managed_stop_posts_only_the_armed_job_cancellation() {
    use gents_loop::tool_call_lifecycle::runtime::{
        call_tool_managed, ToolOutcome, ToolScopeEntry,
    };
    use gents_store::test_support::STALL_CEILING;
    use tokio_util::sync::CancellationToken;

    let server = Server::start().await;
    let stop_path = "jobs/expected/cancel";
    let (home, record) = installed_asking(
        json!([{"id": "start", "method": "POST", "url": server.url("slow")}]),
        Some(json!({
            "method": "POST",
            "url": server.url(stop_path),
            "headers": {"Authorization": "Bearer worker-test"}
        })),
        json!({"OutboundHttp": [server.literal()]}),
        true,
    );
    let reference: gents_documents::PluginToolRef =
        serde_json::from_value(json!({"plugin":format!("{}/{}", record.namespace, record.name)}))
            .unwrap();
    let executor = Arc::new(PluginExecutor::new(Some(home.path().to_owned())));
    let tool = super::tool::PluginTool::resolve(executor, &reference, None).unwrap();
    let cancel = CancellationToken::new();
    let context = ToolScopeEntry::new(None, cancel.clone()).call();
    let invocation = call_tool_managed(&tool, "{}".into(), &context);
    tokio::pin!(invocation);
    tokio::select! {
        outcome = &mut invocation => panic!("tool ended before cancellation: {outcome:?}"),
        result = tokio::time::timeout(STALL_CEILING, server.reached("slow")) => result.unwrap(),
    }
    cancel.cancel();
    assert_eq!(invocation.await, ToolOutcome::Cancelled);
    tokio::time::timeout(STALL_CEILING, server.reached(stop_path))
        .await
        .unwrap();
    assert_eq!(server.hits(), ["slow", stop_path]);
    assert_eq!(
        server.authorization(stop_path).as_deref(),
        Some("Bearer worker-test")
    );
}

#[tokio::test]
async fn a_cancellation_cannot_forward_credentials_to_another_granted_origin() {
    let start = Server::start().await;
    let stop = Server::start().await;
    let (home, record) = installed_asking(
        json!([{"id": "start", "method": "POST", "url": start.url("hello")}]),
        Some(json!({
            "method": "POST",
            "url": stop.url("hello"),
            "headers": {"Authorization": "Bearer worker-test"}
        })),
        json!({"OutboundHttp": [start.literal(), stop.literal()]}),
        true,
    );
    let call = PluginExecutor::new(Some(home.path().to_owned()))
        .call(
            &record,
            json!({}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert_eq!(call.outcome.verdict, PluginVerdict::BadOutput);
    assert!(start.hits().is_empty());
    assert!(stop.hits().is_empty());
}

#[tokio::test]
async fn a_round_asking_both_services_is_bad_output() {
    let canned = json!({
        "http_calls": {"requests": []},
        "model_calls": {"requests": []},
    });
    let (home, mut record) = installed_plugin(
        &asking_plugin_wat("http_calls", "http_results", &canned, false),
        None,
    );
    record.declaration.manifold = Some(
        json!({"fs": "None", "net": {"OutboundHttp": ["api.example.com"]}, "env": "None", "crypto": false, "child_process": false}),
    );
    record.declaration.model_slot = Some("slot".into());
    record.model_binding = Some(gents_pack::plugin::model_binding::ModelBinding {
        node_did: "did:key:owner".into(),
        profile_id: "p".into(),
    });
    record.granted =
        store::grant_on_install(home.path(), &record.namespace, &record.declaration, true).unwrap();
    store::write_record(home.path(), &record).unwrap();
    let endpoint = FixedModelResolver::new(|| gents_pack::plugin::model_binding::ModelEndpoint {
        url: "http://127.0.0.1:9/v1/chat/completions".into(),
        api_key: None,
        model: "m".into(),
        max_concurrent: 1,
        admission: gents_inference::admission::BackendCallPools::default()
            .for_backend("node", "backend", 1, 0),
        connect_timeout: Duration::from_secs(1),
        request_timeout: Duration::from_secs(1),
        max_output_tokens: None,
        profile_visibility: None,
    });
    let call = PluginExecutor::new(Some(home.path().to_owned()))
        .with_models(Arc::new(endpoint))
        .call(
            &record,
            json!({}),
            &gents_loop::tool::ToolCallEnvelope::default(),
        )
        .await
        .unwrap();
    assert_eq!(call.outcome.verdict, PluginVerdict::BadOutput);
    assert_eq!(
        call.outcome.diagnostics,
        "one round asks for exactly one of model_calls, http_calls, tool_calls, data_calls or job_calls"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn two_runtimes_sharing_one_archive_reach_only_their_own_bound_worker_origin() {
    let worker_a = Server::start().await;
    let worker_b = Server::start().await;
    assert_ne!(worker_a.port, worker_b.port);

    let canned = json!({
        "http_calls": {
            "requests": [
                {"id": "a", "url": worker_a.url("hello")},
                {"id": "b", "url": worker_b.url("hello")},
            ],
            "state": {"step": 1}
        }
    });
    let afb = gents_pack::plugin::test_fixtures::build_plugin_afb(&asking_plugin_wat(
        "http_calls",
        "http_results",
        &canned,
        false,
    ));

    let source = tempfile::tempdir().unwrap();
    std::fs::create_dir(source.path().join("plugins")).unwrap();
    std::fs::write(source.path().join("README.md"), "# Shared web pack").unwrap();
    std::fs::write(source.path().join("plugins/browser_exec.afb"), &afb).unwrap();
    let declaration = json!({
        "name": "browser_exec",
        "description": "Browser worker probe",
        "artifact": "plugins/browser_exec.afb",
        "language": "rust",
        "input_schema": {"type": "object"},
        "manifold": {
            "fs": "None",
            "net": {"OutboundHttp": ["http://127.0.0.1:${GENTS_BROWSER_WORKER_PORT:-18765}"]},
            "env": "None",
            "crypto": false,
            "child_process": true
        },
        "service": {
            "argv": [
                "/bin/sh",
                "-c",
                "printf '{\"endpoint\":\"http://127.0.0.1:%s\"}\\n' \"$1\"; exec sleep 60",
                "--",
                "${GENTS_BROWSER_WORKER_PORT:-18765}"
            ],
            "startup_timeout_secs": 2
        }
    });
    let manifest = json!({
        "manifest_version": 1,
        "namespace": "gents",
        "name": "web",
        "version": "1.0.0",
        "description": "Shared archive with per-installation worker port",
        "authors": ["gents"],
        "tags": [],
        "kind": "plugins",
        "assets": ["README.md", "plugins/browser_exec.afb"],
        "plugins": [declaration]
    });
    std::fs::write(
        source.path().join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
    )
    .unwrap();
    let (archive_bytes, _) = gents_pack::pack::archive::pack_dir(source.path()).unwrap();
    let archive = gents_pack::pack::archive::PackArchive::from_bytes(&archive_bytes).unwrap();
    let archived_plugin = archive.manifest().metadata.plugins[0].clone();

    let install_runtime = |port: u16| {
        let home = tempfile::tempdir().unwrap();
        let stored = gents_pack::pack::store::PackStore::new(home.path())
            .import(archive_bytes.as_slice(), None)
            .unwrap();
        let digest_hex = store::content_digest_hex(&afb);
        store::store_bytes(home.path(), &digest_hex, &afb).unwrap();
        let install_variables =
            gents_pack::plugin::authority::resolve_plugin_variables(&archived_plugin, &|name| {
                (name == "GENTS_BROWSER_WORKER_PORT").then(|| port.to_string())
            })
            .unwrap();
        let granted = store::grant_on_install_with_variables(
            home.path(),
            "gents",
            &archived_plugin,
            &install_variables,
            true,
        )
        .unwrap();
        let record = store::InstalledPlugin {
            namespace: "gents".into(),
            name: "browser_exec".into(),
            version: "1.0.0".into(),
            digest: format!("sha256:{digest_hex}"),
            language: "rust".into(),
            declaration: archived_plugin.clone(),
            granted,
            instructions: None,
            owner_pack_coordinate: Some("gents/web".into()),
            owner_pack_digest: Some(stored.header.digest),
            model_binding: None,
            data_unique_keys: Default::default(),
            data_collection_fields: Default::default(),
            data_collection_schemas: Default::default(),
            gents_version: None,
            install_variables,
        };
        assert_eq!(record.declaration, archived_plugin);
        store::write_record(home.path(), &record).unwrap();
        (home, record)
    };

    let (home_a, record_a) = install_runtime(worker_a.port);
    let (home_b, record_b) = install_runtime(worker_b.port);
    let executor_a = PluginExecutor::new(Some(home_a.path().to_owned()));
    let executor_b = PluginExecutor::new(Some(home_b.path().to_owned()));

    let envelope = gents_loop::tool::ToolCallEnvelope::default();
    let (call_a, call_b) = tokio::join!(
        executor_a.call(&record_a, json!({}), &envelope),
        executor_b.call(&record_b, json!({}), &envelope),
    );
    let call_a = call_a.unwrap();
    let call_b = call_b.unwrap();
    assert_eq!(
        call_a.outcome.verdict,
        PluginVerdict::Success,
        "{}",
        call_a.outcome.diagnostics
    );
    assert_eq!(
        call_b.outcome.verdict,
        PluginVerdict::Success,
        "{}",
        call_b.outcome.diagnostics
    );

    assert_eq!(
        call_a.outcome.output["service"]["endpoint"],
        format!("http://127.0.0.1:{}", worker_a.port)
    );
    assert_eq!(call_a.outcome.output["http_results"]["a"]["status"], 200);
    assert!(
        call_a.outcome.output["http_results"]["b"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("not in plugin")),
        "{}",
        call_a.outcome.output
    );

    assert_eq!(
        call_b.outcome.output["service"]["endpoint"],
        format!("http://127.0.0.1:{}", worker_b.port)
    );
    assert_eq!(call_b.outcome.output["http_results"]["b"]["status"], 200);
    assert!(
        call_b.outcome.output["http_results"]["a"]["error"]
            .as_str()
            .is_some_and(|error| error.contains("not in plugin")),
        "{}",
        call_b.outcome.output
    );

    assert_eq!(worker_a.hits(), ["hello"]);
    assert_eq!(worker_b.hits(), ["hello"]);
}
