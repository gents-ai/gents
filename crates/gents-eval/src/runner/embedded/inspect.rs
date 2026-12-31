use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use futures::FutureExt;
use gents_protocol::row::AgentRequestRow;

use super::EmbeddedHome;
use crate::runner::TrialLocator;
use gents_store::config_client::ConfigAccess;
use gents_store::graphql::escape_graphql_string;

const MAX_REQUESTS: usize = 1_000;
const READ_TIMEOUT: Duration = Duration::from_secs(30);

pub const POOLED_REQUESTS_FILE: &str = "pooled_requests.json";
pub const POOLED_TRANSCRIPT_FILE: &str = "pooled_transcript.json";
pub const POOLED_EVIDENCE_FILE: &str = "pooled_evidence.json";

#[derive(Debug, serde::Serialize, serde::Deserialize)]
pub struct RetainedRequest {
    pub request_doc_id: String,
    #[serde(flatten)]
    pub request: AgentRequestRow,
}

/// Reads request content and lineage as the held evaluator who created the trial.
pub async fn inspect_retained_requests(
    edge: &edge::Edge,
    runs_dir: &Path,
    locator: &TrialLocator,
    evaluator: &dyn gents_store::identity::NodeIdentity,
) -> Result<Vec<RetainedRequest>> {
    if let Some(hint) = locator.home_hint.as_deref() {
        let trial_dir = retained_trial_dir(runs_dir, hint)?;
        let pooled_path = trial_dir.join(POOLED_REQUESTS_FILE);
        if pooled_path.exists() {
            let bytes = nuclei::task::spawn_blocking(move || std::fs::read(&pooled_path))
                .await
                .context("reading persisted pooled trial requests")?;
            return serde_json::from_slice(&bytes)
                .context("decoding persisted pooled trial requests");
        }
    }
    read_retained_home(
        edge,
        runs_dir,
        locator,
        evaluator,
        |access, node_did| async move { read_requests(&access, &node_did).await },
    )
    .await
    .context("inspecting retained trial requests")
}

/// Runs `read` over a finished trial's retained home as the held evaluator who
/// created the trial, with the trial node's DID. No runtime or schema installer
/// is started. The blocking task owns the home until shutdown, even if the
/// caller drops its future; a read panic also unwinds only after shutdown.
pub(super) async fn read_retained_home<T, R, Fut>(
    edge: &edge::Edge,
    runs_dir: &Path,
    locator: &TrialLocator,
    evaluator: &dyn gents_store::identity::NodeIdentity,
    read: R,
) -> Result<T>
where
    T: Send + 'static,
    R: FnOnce(ConfigAccess, String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T>>,
{
    let hint = locator
        .home_hint
        .as_deref()
        .context("trial has no retained home")?;
    let trial_dir = retained_trial_dir(runs_dir, hint)?;
    let home_dir = trial_dir.join("home");
    let did = locator.trial_node_did.clone();
    let signing = evaluator.client_signing_capability()?;
    ensure!(
        signing.did() == evaluator.did(),
        "held evaluator signing capability does not match its DID"
    );
    let evaluator_did = identity::Did::new(evaluator.did())?;
    edge.spawn_pinned(move || async move {
        let home = EmbeddedHome::open_for_inspection(&home_dir, &did)
            .await
            .with_context(|| {
                format!(
                    "opening retained trial home {} for inspection",
                    home_dir.display()
                )
            })?;
        let access = ConfigAccess::local_as(home.node.clone(), evaluator_did);
        let result = std::panic::AssertUnwindSafe(read(access, home.did().to_owned()))
            .catch_unwind()
            .await;
        if let Err(error) = home.node.shutdown().await {
            tracing::warn!(error = %gents_protocol::error_chain::ErrorChain(&error), "failed to shut down trial node");
        }
        match result {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
    .within(Duration::MAX)
    .await
    .map_err(|error| anyhow::anyhow!("inspecting retained trial home: {error}"))?
}

pub(super) fn retained_trial_dir(runs_dir: &Path, hint: &str) -> Result<PathBuf> {
    ensure!(
        !hint.is_empty()
            && Path::new(hint)
                .components()
                .all(|component| matches!(component, Component::Normal(_))),
        "retained trial home hint must be a relative path without traversal"
    );
    let trial_dir = runs_dir.join(hint);
    let resolved_runs = runs_dir
        .canonicalize()
        .context("resolving the eval runs directory")?;
    for path in [
        trial_dir.clone(),
        trial_dir.join("home"),
        trial_dir.join("workspace"),
    ] {
        match path.canonicalize() {
            Ok(resolved) => ensure!(
                resolved.starts_with(&resolved_runs),
                "retained trial path {} resolves outside the eval runs directory",
                path.display()
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("resolving {}", path.display()))
            }
        }
    }
    Ok(trial_dir)
}

pub(super) async fn read_requests(
    access: &ConfigAccess,
    node_did: &str,
) -> Result<Vec<RetainedRequest>> {
    let query = format!(
        r#"{{ AgentRequest(
            filter: {{ node_did: {{ _eq: "{}" }} }},
            order: {{ created_at: ASC }}, limit: {}
        ) {{
            _docID request_id purpose node_did requester_did agent_did session_id
            content input lifecycle_state failure_reason created_at execution_origin
            runtime_source_request_id runtime_source_kind
            retry_parent_request retry_parent_request_doc_id retry_root_request
            superseded_by_request superseded_by_request_doc_id
            caused_by_parent_request_id caused_by_parent_request_doc_id
            caused_by_parent_tool_call_id caused_by_parent_tool_call_doc_id
            caused_by_trigger_id caused_by_trigger_doc_id caused_by_trigger_kind
            caused_by_source_doc_id caused_by_correlation caused_by_trigger_context
        }} }}"#,
        escape_graphql_string(node_did),
        MAX_REQUESTS + 1,
    );
    let response = nuclei::time::timeout(READ_TIMEOUT, access.execute(&query))
        .await
        .context("retained trial request inspection timed out")??;
    decode_requests(response)
}

fn decode_requests(response: serde_json::Value) -> Result<Vec<RetainedRequest>> {
    let rows = response
        .get("data")
        .and_then(|data| data.get("AgentRequest"))
        .and_then(serde_json::Value::as_array)
        .context("retained trial request query returned no rows array")?;
    ensure!(
        rows.len() <= MAX_REQUESTS,
        "retained trial has more than {MAX_REQUESTS} requests; inspection refuses to omit request content or lineage"
    );
    rows.iter()
        .cloned()
        .map(|row| {
            let request: AgentRequestRow =
                serde_json::from_value(row).context("decoding retained trial request")?;
            let request_doc_id = request
                .doc_id
                .clone()
                .context("retained trial request has no physical document ID")?;
            Ok(RetainedRequest {
                request_doc_id,
                request,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gents_store::identity::{KeyIdentity, NodeIdentity};

    fn locator(did: &str, hint: &str) -> TrialLocator {
        TrialLocator {
            trial_node_did: did.into(),
            peer_node_dids: Vec::new(),
            session_id: "session".into(),
            home_hint: Some(hint.into()),
        }
    }

    async fn close(home: EmbeddedHome) {
        home.node.shutdown().await.expect("shutdown node");
    }

    #[nuclei::test]
    async fn retained_requests_preserve_content_and_lineage_under_the_trial_identity() {
        use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
        use gents_session::request::lifecycle::{
            build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
            RequestSigner, RequestSpec, RetryLink,
        };
        let runs = tempfile::tempdir().unwrap();
        let path = runs.path().join("trial/home");
        let db = crate::support::trial_store_at(&path).await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "eval-inspect-retained").await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, client) = signed_home.into_parts();
        let did = db.node_identity.did().to_owned();
        let content = "original \"prompt\"\nwith full content";
        let request_spec = |request_id: &str, body: &str, created_at: &str| {
            RequestSpec::new(
                RequestPurpose::Normal,
                RequestIdentity {
                    request_id: request_id.to_owned(),
                    node_did: did.clone(),
                    requester_did: Some(user.did().to_owned()),
                    agent_did: binding.agent_did.clone(),
                    session_id: "session".to_owned(),
                    content: body.to_owned(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: created_at.to_owned(),
                },
                AgentRequestAdmissionRecord::client(user.did()),
            )
        };
        let root = build_signed_client_request(
            &client,
            request_spec("root", content, "2026-01-01T00:00:00Z"),
            RequestSigner::Identity(&user),
        )
        .await
        .unwrap();
        submit_client_request(&client, &root).await.unwrap();
        let response = client
            .execute("{ AgentRequest(filter: {request_id: {_eq: \"root\"}}) { _docID } }")
            .await
            .unwrap();
        let root_doc = response["data"]["AgentRequest"][0]["_docID"]
            .as_str()
            .unwrap()
            .to_owned();
        let mut child = request_spec("child", "child prompt", "2026-01-01T00:00:01Z");
        child.retry = Some(RetryLink {
            parent_request_id: Some("root".into()),
            parent_request_doc_id: Some(root_doc.clone()),
            root_request_id: "root".into(),
            retry_count: 1,
        });
        let child = build_signed_client_request(&client, child, RequestSigner::Identity(&user))
            .await
            .unwrap();
        submit_client_request(&client, &child).await.unwrap();
        let denied = KeyIdentity::load_or_create(runs.path().join("denied.key"), None).unwrap();
        let admin = ConfigAccess::local_as(db.node.clone(), identity::Did::new(&did).unwrap());
        for permission in [
            gents_store::config_client::NodePermission::DocumentRead,
            gents_store::config_client::NodePermission::CollectionGet,
        ] {
            admin
                .grant_node_permission(&identity::Did::new(denied.did()).unwrap(), permission)
                .await
                .unwrap();
        }
        let denied_access =
            ConfigAccess::local_as(db.node.clone(), identity::Did::new(denied.did()).unwrap());
        let query = format!(
            r#"{{ AgentRequest(filter: {{node_did: {{_eq: "{}"}}}}) {{content}} }}"#,
            escape_graphql_string(&did)
        );
        let denied_rows = denied_access.execute(&query).await.unwrap();
        assert!(denied_rows["data"]["AgentRequest"]
            .as_array()
            .unwrap()
            .is_empty());
        drop(denied_access);
        drop(admin);
        db.node.shutdown().await.expect("shutdown node");
        drop(db);
        let key = std::fs::read(path.join("node.key")).unwrap();
        let at = locator(&did, "trial");
        for _ in 0..2 {
            let requests = inspect_retained_requests(
                &gents_store::test_support::test_edge(),
                runs.path(),
                &at,
                &user,
            )
            .await
            .unwrap();
            assert_eq!(requests.len(), 2);
            assert_eq!(requests[0].request.content.as_deref(), Some(content));
            assert!(!requests[0].request_doc_id.is_empty());
            let child = &requests[1].request;
            assert_eq!(child.session_id.as_deref(), Some("session"));
            assert_eq!(child.retry_root_request.as_deref(), Some("root"));
            assert_eq!(child.retry_parent_request.as_deref(), Some("root"));
            assert_eq!(
                child.retry_parent_request_doc_id.as_deref(),
                Some(root_doc.as_str())
            );
            assert_eq!(std::fs::read(path.join("node.key")).unwrap(), key);
        }
    }

    #[test]
    fn retained_decoder_preserves_recorded_causal_and_runtime_lineage() {
        let rows = decode_requests(serde_json::json!({"data": {"AgentRequest": [{
            "_docID": "child-doc", "request_id": "child",
            "caused_by_parent_request_id": "root",
            "caused_by_parent_tool_call_id": "call",
            "caused_by_source_doc_id": "source",
            "runtime_source_request_id": "root",
            "runtime_source_kind": "session_message"
        }]}}))
        .unwrap();
        let child = &rows[0].request;
        assert_eq!(child.caused_by_parent_request_id.as_deref(), Some("root"));
        assert_eq!(child.caused_by_parent_tool_call_id.as_deref(), Some("call"));
        assert_eq!(child.caused_by_source_doc_id.as_deref(), Some("source"));
        assert_eq!(child.runtime_source_request_id.as_deref(), Some("root"));
        assert_eq!(
            child.runtime_source_kind.as_deref(),
            Some("session_message")
        );
    }

    #[nuclei::test]
    async fn retained_requests_refuse_missing_mismatched_and_held_homes() {
        let runs = tempfile::tempdir().unwrap();
        let path = runs.path().join("trial/home");
        let evaluator =
            KeyIdentity::load_or_create(runs.path().join("evaluator.key"), None).unwrap();
        let home = EmbeddedHome::create_retained(&path).await.unwrap();
        let at = locator(home.did(), "trial");
        let admin =
            ConfigAccess::local_as(home.node.clone(), identity::Did::new(home.did()).unwrap());
        for permission in [
            gents_store::config_client::NodePermission::CollectionGet,
            gents_store::config_client::NodePermission::DocumentRead,
        ] {
            admin
                .grant_node_permission(&identity::Did::new(evaluator.did()).unwrap(), permission)
                .await
                .unwrap();
        }
        drop(admin);
        let held = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &evaluator,
        )
        .await
        .unwrap_err();
        let held_text = format!("{held:#}");
        assert!(
            held_text.contains("already open in this process")
                || held_text.contains("already locked for read-write access")
                || (held_text.contains("another Gents runtime")
                    && held_text.contains("already using")
                    && held_text.contains(&path.display().to_string())),
            "{held:#}"
        );
        close(home).await;
        let mismatch = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &locator("did:key:other", "trial"),
            &evaluator,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{mismatch:#}").contains("does not match recorded DID"),
            "{mismatch:#}"
        );
        assert!(inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &evaluator
        )
        .await
        .unwrap()
        .is_empty());
        std::fs::remove_file(path.join("node.key")).unwrap();
        let missing = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &evaluator,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{missing:#}").contains("identity key does not exist"),
            "{missing:#}"
        );
        assert!(!path.join("node.key").exists());
        let missing = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &locator(&at.trial_node_did, "missing"),
            &evaluator,
        )
        .await
        .unwrap_err();
        assert!(format!("{missing:#}").contains("is missing"), "{missing:#}");
        assert!(!runs.path().join("missing").exists());
    }

    #[nuclei::test]
    async fn failed_inspection_releases_the_store_without_installing_schemas() {
        let runs = tempfile::tempdir().unwrap();
        let path = runs.path().join("trial/home");
        let evaluator =
            KeyIdentity::load_or_create(runs.path().join("evaluator.key"), None).unwrap();
        std::fs::create_dir_all(&path).unwrap();
        let identity = KeyIdentity::load_or_create(path.join("node.key"), None).unwrap();
        let at = locator(identity.did(), "trial");
        let missing = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &evaluator,
        )
        .await
        .unwrap_err();
        assert!(
            format!("{missing:#}").contains("no existing database"),
            "{missing:#}"
        );
        assert!(!path.join("MANIFEST").exists());
        let node = gents::defra_node::Node::builder()
            .data_path(&path)
            .with_regolith_options(gents_store::local::storage_backend::regolith_options(
                gents_store::local::storage_backend::StoreMemory::SERVER,
            ))
            .with_node_identity_did(identity.did())
            .build()
            .await
            .unwrap();
        node.shutdown().await.expect("shutdown node");
        drop(node);
        for _ in 0..2 {
            let error = inspect_retained_requests(
                &gents_store::test_support::test_edge(),
                runs.path(),
                &at,
                &evaluator,
            )
            .await
            .unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains("no existing database"), "{error}");
            assert!(!error.contains("already open"), "{error}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn retained_paths_refuse_symlinked_trial_home_and_workspace() {
        use std::os::unix::fs::symlink;
        for component in ["trial", "trial/home", "trial/workspace"] {
            let runs = tempfile::tempdir().unwrap();
            let outside = tempfile::tempdir().unwrap();
            let path = runs.path().join(component);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            symlink(outside.path(), &path).unwrap();
            let error = retained_trial_dir(runs.path(), "trial").unwrap_err();
            assert!(error
                .to_string()
                .contains("outside the eval runs directory"));
        }
    }

    #[nuclei::test]
    async fn retained_inspection_and_transcript_export_succeed_after_scratch_prune() {
        use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
        use gents_session::request::lifecycle::{
            build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
            RequestSigner, RequestSpec,
        };

        let runs = tempfile::tempdir().unwrap();
        let trial_dir = runs.path().join("trial");
        let home_dir = trial_dir.join("home");
        let workspace = trial_dir.join("workspace");
        let db = crate::support::trial_store_at(&home_dir).await;
        let signed_home =
            gents_documents::test_support::SignedHome::enroll(db, "eval-inspect-pruned").await;
        let binding = gents_inference::test_support::default_agent(&signed_home).await;
        let (db, user, client) = signed_home.into_parts();
        let did = db.node_identity.did().to_owned();
        let request = build_signed_client_request(
            &client,
            RequestSpec::new(
                RequestPurpose::Normal,
                RequestIdentity {
                    request_id: "pruned-req".to_owned(),
                    node_did: did.clone(),
                    requester_did: Some(user.did().to_owned()),
                    agent_did: binding.agent_did.clone(),
                    session_id: "session".to_owned(),
                    content: "survives scratch pruning".to_owned(),
                    execution_origin: ExecutionOrigin::Interactive,
                    created_at: "2026-01-01T00:00:00Z".to_owned(),
                },
                AgentRequestAdmissionRecord::client(user.did()),
            ),
            RequestSigner::Identity(&user),
        )
        .await
        .unwrap();
        submit_client_request(&client, &request).await.unwrap();
        db.node.shutdown().await.expect("shutdown node");
        drop(db);

        std::fs::create_dir_all(home_dir.join("packs/unpacked")).unwrap();
        std::fs::write(home_dir.join("packs/unpacked/core.pack"), b"core").unwrap();
        std::fs::create_dir_all(home_dir.join("plugins/installed")).unwrap();
        std::fs::write(home_dir.join("plugins/installed/p.wasm"), b"wasm").unwrap();
        std::fs::create_dir_all(home_dir.join("keys")).unwrap();
        std::fs::write(home_dir.join("keys/store.key"), b"key").unwrap();
        std::fs::write(home_dir.join("init.json"), b"{}").unwrap();
        std::fs::create_dir_all(home_dir.join("eval")).unwrap();
        std::fs::write(home_dir.join("eval/server.stderr.log"), b"ok\n").unwrap();
        std::fs::create_dir_all(workspace.join(".gents-tmp")).unwrap();
        std::fs::write(workspace.join(".gents-tmp/tmp.bin"), b"tmp").unwrap();
        std::fs::write(workspace.join("artifact.txt"), b"keep").unwrap();

        let caller_workspace = runs.path().join("caller-workspace");
        std::fs::create_dir_all(caller_workspace.join(".gents-tmp")).unwrap();
        std::fs::write(caller_workspace.join(".gents-tmp/keep.bin"), b"keep").unwrap();

        let executor = crate::runner::embedded::HostDrivenExecutor::child_process(
            PathBuf::from("gents"),
            crate::runner::Placement::dedicated_single(),
            runs.path().to_path_buf(),
            gents_store::test_support::test_edge(),
        )
        .unwrap()
        .with_trial_workspace(caller_workspace.clone());

        let (override_ws, override_owned) =
            executor.workspace_dir_for_trial("caller-trial", &trial_dir);
        assert_eq!(override_ws, caller_workspace);
        assert!(!override_owned);
        crate::runner::embedded::executor::host_driven::prune_retained_trial_scratch_sync(
            &[],
            override_owned.then_some(override_ws.as_path()),
        );

        let (trial_ws, trial_owned) = executor.workspace_dir_for_trial("owned-trial", &trial_dir);
        assert_eq!(trial_ws, workspace);
        assert!(trial_owned);
        crate::runner::embedded::executor::host_driven::prune_retained_trial_scratch_sync(
            std::slice::from_ref(&home_dir),
            trial_owned.then_some(trial_ws.as_path()),
        );

        assert!(!home_dir.join("packs").exists());
        assert!(home_dir.join("plugins/installed/p.wasm").is_file());
        assert!(!workspace.join(".gents-tmp").exists());
        assert!(caller_workspace.join(".gents-tmp/keep.bin").is_file());
        assert!(home_dir.join("data").is_dir());
        assert!(home_dir.join("keys/store.key").is_file());
        assert!(home_dir.join("init.json").is_file());
        assert!(home_dir.join("eval/server.stderr.log").is_file());
        assert!(workspace.join("artifact.txt").is_file());

        let at = locator(&did, "trial");
        let requests = inspect_retained_requests(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &user,
        )
        .await
        .unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].request.content.as_deref(),
            Some("survives scratch pruning")
        );

        let transcript = crate::runner::embedded::export_retained_transcript(
            &gents_store::test_support::test_edge(),
            runs.path(),
            &at,
            &user,
            vec!["pruned-req".to_owned()],
            crate::runner::embedded::TranscriptOptions {
                calls: crate::runner::embedded::TranscriptCalls::All,
                redaction:
                    gents_observe::observe::adapter_projection::ProjectionRedactionMode::Full,
            },
        )
        .await
        .unwrap();
        assert_eq!(transcript.stages.len(), 1);
        assert_eq!(transcript.stages[0].request_id, "pruned-req");
    }
}
