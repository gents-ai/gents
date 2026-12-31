use super::*;
use crate::runner::cluster::in_process::{EventSourcesReadyObserver, Reconciled};
use crate::runner::cluster::{
    EvalCluster, InProcessNodeControl, NodeControl as _, NodeHandle, Scope, TenantHandle,
};
use crate::runner::embedded::executor::install::{install, install_schema};
use crate::runner::embedded::executor::tests::{
    assert_failure_class, configured_trial, seed_request_with_state, write_slot_pack, EmbeddedTrial,
};
use crate::runner::embedded::executor::SETTLE_QUIET;
use crate::runner::embedded::home::{boot_runtime, EmbeddedHome, RunningRuntime};
use crate::runner::embedded::observe::classify_request_outcome;
use crate::runner::executor::Isolation;
use crate::runner::executor::{CaptureResult, FixtureDocument};
use crate::test_support::doubles::StaticNodeControl;
use gents::DocumentRuntimeOptions;
use gents_session::request::lifecycle::{
    build_signed_client_request, ExecutionOrigin, RequestIdentity, RequestSigner, RequestSpec,
};
use gents_store::config_client::{ConfigAccess, GraphqlEndpoint};
use nuclei::sync::watch;

use serde_json::json;
use std::path::Path;
use std::sync::Arc;

fn cluster_for_booted(
    home: EmbeddedHome,
    runtime: RunningRuntime,
    ready: watch::Receiver<Reconciled>,
    evaluator_did: &str,
    workspace: &Path,
) -> (EvalCluster, TenantHandle) {
    let evaluator = home.evaluator_identity(evaluator_did).unwrap();
    let capability =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("evaluator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
    let control = InProcessNodeControl::from_booted(home, runtime, ready, None);
    let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
    let cluster = EvalCluster::new(
        vec![NodeHandle::new(endpoint, Box::new(control))],
        Scope::Dedicated,
    )
    .unwrap();
    let tenant =
        TenantHandle::from_cluster(&cluster, evaluator, capability, workspace.to_path_buf())
            .unwrap();
    (cluster, tenant)
}

fn cluster_for_exited(
    home: EmbeddedHome,
    ready: watch::Receiver<Reconciled>,
    evaluator_did: &str,
    workspace: &Path,
) -> (EvalCluster, TenantHandle) {
    let evaluator = home.evaluator_identity(evaluator_did).unwrap();
    let capability =
        gents_store::identity::KeyIdentity::load_or_create(home.path().join("evaluator.key"), None)
            .unwrap()
            .client_signing_capability()
            .unwrap();
    let control = InProcessNodeControl::from_exited(home, ready);
    let endpoint = GraphqlEndpoint::anonymous(control.graphql_url());
    let cluster = EvalCluster::new(
        vec![NodeHandle::new(endpoint, Box::new(control))],
        Scope::Dedicated,
    )
    .unwrap();
    let tenant =
        TenantHandle::from_cluster(&cluster, evaluator, capability, workspace.to_path_buf())
            .unwrap();
    (cluster, tenant)
}

#[nuclei::test]
async fn a_cancelled_seed_stage_is_runtime_before_any_request_exists() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec) = EmbeddedTrial::new(dir.path(), "seed-cancel")
        .with_spec(|spec| {
            spec.fixtures
                .seed_schemas
                .push("type NoSuchItem { label: String }".to_owned());
        })
        .bind()
        .await;
    let cancel = CancellationToken::new();
    let stage = StageSpec {
        stage_id: "fire".into(),
        prompt: String::new(),
        seed: Some(FixtureDocument {
            collection: "NoSuchItem".into(),
            document: json!({}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        }),
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "s".into(),
        home_hint: None,
    };
    let (_ready_tx, never_ready) = watch::channel(None);
    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let (cluster, tenant) =
        cluster_for_exited(home, never_ready, &spec.evaluator_did, Path::new("."));
    let stage_env = StageEnv {
        agent_did: "did:test:unselected",
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scopes: std::slice::from_ref(&scope),
        fixture: None,
        bindings: None,
        settle_quiet: SETTLE_QUIET,
    };
    let observed = {
        let mut stage_run = std::pin::pin!(submit_and_observe(
            &spec,
            &stage_env,
            &stage,
            stage_env.on_node(0).unwrap(),
            false,
        ));
        nuclei::time::timeout(Duration::from_secs(5), async {
            nuclei::select! {
                biased;
                observed = &mut stage_run => return observed,
                () = nuclei::task::yield_now() => {}
            }
            cancel.cancel();
            stage_run.await
        })
        .await
        .expect("the cancel ends the stage at once")
    };
    assert_eq!(
        (observed.request_id, observed.failure_kind),
        (None, Some(OutcomeKind::Runtime))
    );
    assert_eq!(observed.terminal_state, None);
    cluster.shutdown().await;
}

#[nuclei::test]
async fn a_node_the_trial_did_not_provision_is_refused_rather_than_read_as_node_zero() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec) = EmbeddedTrial::new(dir.path(), "one-node").bind().await;
    let cancel = CancellationToken::new();
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "s".into(),
        home_hint: None,
    };
    let (_ready_tx, never_ready) = watch::channel(None);
    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let (cluster, tenant) =
        cluster_for_exited(home, never_ready, &spec.evaluator_did, Path::new("."));
    let stage_env = StageEnv {
        agent_did: "did:test:subject",
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scopes: std::slice::from_ref(&scope),
        fixture: None,
        bindings: None,
        settle_quiet: SETTLE_QUIET,
    };
    assert_eq!(stage_env.agent_did_for_node(0).unwrap(), "did:test:subject");
    assert!(stage_env.scope_for_node(0).is_ok());
    for node in [1, 7] {
        assert_eq!(
            stage_env.agent_did_for_node(node).unwrap_err().to_string(),
            format!("the trial installed no subject on node {node}")
        );
        assert_eq!(
            stage_env.scope_for_node(node).err().unwrap().to_string(),
            format!("the trial holds no scope for node {node}")
        );
        assert!(stage_env.on_node(node).is_err());
    }
    cluster.shutdown().await;
}

#[test]
fn a_stage_prompt_binds_the_trial_token_only_on_a_cluster_of_peers() {
    let node = |did: &str| {
        let control = StaticNodeControl {
            node_did: did.to_owned(),
            ..Default::default()
        };
        NodeHandle::new(GraphqlEndpoint::anonymous(""), Box::new(control))
    };
    let cluster = |dids: &[&str]| {
        EvalCluster::new(dids.iter().map(|did| node(did)).collect(), Scope::Dedicated).unwrap()
    };
    let stage = StageSpec {
        stage_id: "ask".into(),
        prompt: "Read $trial beside $node_0_did.".into(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: Some(gents_documents::EvalContinuation {
            prompt: "Carry on for $trial.".into(),
            max: 1,
            until: "rows".into(),
        }),
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let alone = bound_to_cluster(&stage, &cluster(&["did:test:zero"]), "did:test:zero");
    assert_eq!(alone.prompt, "Read $trial beside did:test:zero.");
    assert_eq!(alone.continuation.unwrap().prompt, "Carry on for $trial.");
    let peered = bound_to_cluster(
        &stage,
        &cluster(&["did:test:zero", "did:test:one"]),
        "did:test:one",
    );
    assert_eq!(peered.prompt, "Read did:test:one beside did:test:zero.");
    assert_eq!(
        peered.continuation.unwrap().prompt,
        "Carry on for did:test:one."
    );
}

#[nuclei::test]
async fn trial_teardown_settles_scheduled_inference_without_expiring_its_lease() {
    use gents_inference::test_support::scripted_backend::{
        ScriptedBackend, StreamPlan, StreamResponse, StreamScript,
    };

    for cancel_stage in [false, true] {
        let marker = "scheduled-trial-teardown";
        let backend = ScriptedBackend::start_with_plans(
            "frozen-model",
            vec![StreamPlan::new(
                marker,
                vec![StreamResponse::Stream(StreamScript::paused(
                    marker,
                    ["received before shutdown"],
                ))],
            )],
        )
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let (home, spec, agent_did) = Box::pin(
            EmbeddedTrial::new(dir.path(), "scheduled-teardown")
                .retained_at(dir.path().join("home"))
                .with_spec(|spec| spec.inference.backend["endpoint"] = json!(backend.endpoint()))
                .install(),
        )
        .await;
        let (runtime, _) = Box::pin(boot_runtime(
            &home,
            home.node_identity.clone(),
            DocumentRuntimeOptions::default(),
        ))
        .await
        .unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let home_dir = home.path().to_path_buf();
        let (cluster, tenant) = cluster_for_booted(
            home,
            runtime,
            watch::channel(None).1,
            &spec.evaluator_did,
            &dir.path().join("workspace"),
        );
        let evaluator_key = tenant.user_identity_arc();
        let evaluator_signing = tenant.signing_capability().clone();
        let client = tenant.primary_access();
        let request = build_signed_client_request(
            client,
            RequestSpec::new(
                gents_protocol::request_admission::RequestPurpose::Normal,
                RequestIdentity {
                    request_id: request_id.clone(),
                    node_did: cluster.primary().did().into(),
                    requester_did: Some(spec.evaluator_did.clone()),
                    agent_did: agent_did.clone(),
                    session_id: uuid::Uuid::new_v4().to_string(),
                    content: marker.into(),
                    execution_origin: ExecutionOrigin::Scheduled,
                    created_at: chrono::Utc::now()
                        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
                },
                gents_protocol::request_admission::AgentRequestAdmissionRecord::client(
                    &spec.evaluator_did,
                ),
            ),
            RequestSigner::Identity(tenant.user_identity()),
        )
        .await
        .unwrap();
        gents_session::request::lifecycle::submit_client_request(client, &request)
            .await
            .unwrap();
        nuclei::time::timeout(Duration::from_secs(30), backend.wait_for_chunks(marker, 1))
            .await
            .expect("scheduled inference must reach its paused provider stream");
        let before = collect_request_evidence_with_access(client, &request_id)
            .await
            .unwrap();
        assert!(before
            .inference_calls
            .iter()
            .any(|call| call.call_state.as_deref() == Some("running")));

        if cancel_stage {
            let cancel = CancellationToken::new();
            cancel.cancel();
            let (terminal, stopped, cancelled) = nuclei::time::timeout(
                Duration::from_secs(30),
                observe_stage_terminal(client, &cancel, cluster.primary(), &request_id, None),
            )
            .await
            .expect("stage cancellation must settle active inference");
            assert!(stopped);
            assert!(cancelled);
            assert_eq!(
                terminal.unwrap().terminal_state,
                Some(RequestLifecycleState::Interrupted)
            );
        }

        nuclei::time::timeout(Duration::from_secs(30), cluster.shutdown())
            .await
            .expect("trial shutdown must settle active inference");

        let mut reopened = EmbeddedHome::open_retained(&home_dir).await.unwrap();
        reopened.set_evaluator(evaluator_key, evaluator_signing);
        let reopened_client = reopened.client_access(&spec.evaluator_did).unwrap();

        let state = poll_request_with_access(&reopened_client, &request_id)
            .await
            .unwrap()
            .unwrap();
        let lifecycle_state =
            RequestLifecycleState::parse(state.lifecycle_state.as_deref().unwrap()).unwrap();
        if cancel_stage {
            assert_eq!(lifecycle_state, RequestLifecycleState::Interrupted);
        } else {
            assert_eq!(lifecycle_state, RequestLifecycleState::WaitingForBackend);
            let doc_id = state.doc_id.as_deref().expect("request doc_id");
            let lease_query = gents_protocol::document_query::Query::select(
                gents_protocol::document_query::Selection::doc_id().field(
                    gents_protocol::document_query::fields::agent_request::EXECUTION_LEASE_EXPIRES_AT,
                ),
            )
            .filter(gents_protocol::document_query::Filter::eq(
                gents_protocol::document_query::fields::agent_request::DOC_ID,
                doc_id,
            ))
            .limit(1)
            .render();
            let lease_row =
                &reopened_client.read(&lease_query).await.unwrap()["data"]["AgentRequest"][0];
            assert!(
                lease_row["execution_lease_expires_at"].is_null(),
                "shutdown park must clear execution_lease_expires_at: {lease_row}"
            );
            let wait_query = gents_protocol::document_query::Query::select(
                gents_protocol::document_query::Selection::new().field(
                    gents_protocol::document_query::fields::agent_request_backend_wait::WAIT_KIND,
                ),
            )
            .filter(gents_protocol::document_query::Filter::eq(
                gents_protocol::document_query::fields::agent_request_backend_wait::REQUEST_DOC_ID,
                doc_id,
            ))
            .limit(1)
            .render();
            let wait_kind = &reopened_client.read(&wait_query).await.unwrap()["data"]
                ["AgentRequestBackendWait"][0]["wait_kind"];
            assert_eq!(wait_kind, "shutdown");
        }
        let evidence = collect_request_evidence_with_access(&reopened_client, &request_id)
            .await
            .unwrap();
        assert!(!evidence.inference_calls.is_empty());
        assert!(evidence.inference_calls.iter().all(|call| {
            matches!(
                call.call_state.as_deref(),
                Some("completed" | "failed" | "cancelled")
            ) && call.ended_at.is_some()
        }));
        assert_ne!(
            classify_request_outcome(Some(lifecycle_state), false, &evidence),
            Some("infrastructure"),
            "{evidence:?}"
        );
        drop(reopened);
    }
}

#[nuclei::test]
async fn a_stage_that_could_not_be_submitted_still_runs_its_captures() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) = configured_trial(dir.path(), "submit-failure").await;
    let workspace = dir.path().join("workspace");
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "s-1".to_string(),
        home_hint: None,
    };
    let stage = StageSpec {
        stage_id: "only".to_string(),
        prompt: "hello".to_string(),
        seed: None,
        expect_fire: true,
        deadline_secs: Some(1),
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: vec![
            Capture::Documents {
                name: "requests".to_string(),
                collection: "AgentRequest".to_string(),
                filter: json!({"request_id": {"_eq": "seeded"}}),
                fields: vec!["agent_did".to_string()],
                signer: false,
                signed_by: None,
                node: None,
            },
            Capture::Documents {
                name: "unreadable".to_string(),
                collection: "NoSuchCollection".to_string(),
                filter: json!({}),
                fields: Vec::new(),
                signer: false,
                signed_by: None,
                node: None,
            },
        ],
    };

    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let (cluster, tenant) = cluster_for_exited(
        home,
        watch::channel(None).1,
        &spec.evaluator_did,
        &workspace,
    );
    super::super::submit::submit_stage(
        tenant.primary_access(),
        tenant.user_identity(),
        cluster.primary().did(),
        &locator.session_id,
        &agent_did,
        &stage,
        "seeded",
    )
    .await
    .unwrap();
    let evidence = run_stage(
        &spec,
        &StageEnv {
            agent_did: "did:test:unselected",
            peer_agent_dids: &[],
            cancel: &CancellationToken::new(),
            cluster: &cluster,
            tenant: &tenant,
            pooled_wave_concurrency: None,
            locator: &locator,
            scopes: std::slice::from_ref(&scope),
            fixture: None,
            bindings: None,
            settle_quiet: SETTLE_QUIET,
        },
        &stage,
        false,
    )
    .await;

    assert_eq!(evidence.stage_id, "only");
    assert_eq!(evidence.request_id, None);
    assert_failure_class(
        evidence.failure_kind,
        OutcomeKind::Infrastructure,
        crate::EvidenceClass::NotEvidence,
    );
    let CaptureResult::Documents { rows } = &evidence.captures["requests"] else {
        panic!("expected a document capture, got {:?}", evidence.captures);
    };
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0]["agent_did"], agent_did);
    assert!(
        !evidence.captures.contains_key("unreadable"),
        "{:?}",
        evidence.captures
    );
    cluster.shutdown().await;
}

#[nuclei::test]
async fn a_runtime_that_exits_mid_stage_fails_the_stage_as_runtime_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) = configured_trial(dir.path(), "runtime-exit").await;
    let workspace = dir.path().join("workspace");
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "s-1".to_string(),
        home_hint: None,
    };
    let stage = StageSpec {
        stage_id: "only".to_string(),
        prompt: "hello".to_string(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let (cluster, tenant) = cluster_for_exited(
        home,
        watch::channel(None).1,
        &spec.evaluator_did,
        &workspace,
    );

    let evidence = nuclei::time::timeout(
        Duration::from_secs(30),
        run_stage(
            &spec,
            &StageEnv {
                agent_did: &agent_did,
                peer_agent_dids: &[],
                cancel: &CancellationToken::new(),
                cluster: &cluster,
                tenant: &tenant,
                pooled_wave_concurrency: None,
                locator: &locator,
                scopes: std::slice::from_ref(&scope),
                fixture: None,
                bindings: None,
                settle_quiet: SETTLE_QUIET,
            },
            &stage,
            false,
        ),
    )
    .await
    .expect("a dead runtime is not waited out to the stage deadline");

    assert!(evidence.request_id.is_some(), "the stage was submitted");
    assert_eq!(evidence.failure_kind, Some(OutcomeKind::Runtime));
    assert_eq!(evidence.provider_reason, None);
    cluster.shutdown().await;
}

#[nuclei::test]
async fn a_seed_template_failure_ends_the_stage_before_its_deadline() {
    let backend =
        gents_inference::test_support::scripted_backend::ScriptedBackend::start_with_plans(
            "frozen-model",
            Vec::new(),
        )
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let pack_dir = dir.path().join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let path = pack_dir.join("pack_config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    config["tasks"] = json!([{
        "task_id": "seed-task",
        "agent_did": "gents:agent-slot:subject",
        "prompt_template": "{{ doc.payload.required }}"
    }]);
    config["event_sources"] = json!([{
        "event_source_id": "seed-source",
        "source_collection": "EvalSeed"
    }]);
    config["triggers"] = json!([{
        "trigger_id": "seed-trigger",
        "task_id": "seed-task",
        "source": {"kind": "event", "event_source_id": "seed-source"}
    }]);
    std::fs::write(path, serde_json::to_vec(&config).unwrap()).unwrap();
    let (home, spec) = EmbeddedTrial::new(dir.path(), "seed-template-failure")
        .with_prepared_pack()
        .with_spec(|spec| {
            spec.inference.backend["endpoint"] = json!(backend.endpoint());
            spec.fixtures
                .seed_schemas
                .push("type EvalSeed { payload: JSON }".to_owned());
        })
        .bind()
        .await;
    let workspace = dir.path().join("workspace");
    install_schema(
        &ConfigAccess::local(home.node.clone()),
        "type EvalSeed { payload: JSON }",
    )
    .await
    .unwrap();
    let installed = install(&spec, &home, &workspace, &[], Isolation::Embedded)
        .await
        .unwrap();
    let agent_did = installed.agent_did.clone();
    let (event_sources_ready, ready) = watch::channel(None);
    let options = DocumentRuntimeOptions {
        runtime_snapshot_observer: Some(Arc::new(EventSourcesReadyObserver(event_sources_ready))),
        ..Default::default()
    };
    let (runtime, _agent) = crate::runner::embedded::home::boot_runtime_within(
        &home,
        home.node_identity.clone(),
        options,
        Duration::from_secs(30),
    )
    .await
    .unwrap();
    let locator = TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "seed-session".into(),
        home_hint: None,
    };
    let scope = TrialScopeHandle::new(
        crate::runner::embedded::executor::scope::TrialScope::from_installed(
            home.did(),
            &locator.session_id,
            &installed,
        ),
    );
    let stage = StageSpec {
        stage_id: "seed".into(),
        prompt: String::new(),
        seed: Some(FixtureDocument {
            collection: "EvalSeed".into(),
            document: json!({"payload": {}}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        }),
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: vec![Capture::Documents {
            name: "trigger".into(),
            collection: "Trigger".into(),
            filter: json!({"trigger_id": {"_eq": "seed-trigger"}}),
            fields: vec![
                "last_status".into(),
                "last_error".into(),
                "last_fired_source_doc_id".into(),
            ],
            signer: false,
            signed_by: None,
            node: None,
        }],
    };
    let (cluster, tenant) = cluster_for_booted(
        home,
        runtime,
        ready.clone(),
        &spec.evaluator_did,
        &workspace,
    );
    let result = nuclei::time::timeout(
        Duration::from_secs(30),
        run_stage(
            &spec,
            &StageEnv {
                agent_did: &agent_did,
                peer_agent_dids: &[],
                cancel: &CancellationToken::new(),
                cluster: &cluster,
                tenant: &tenant,
                pooled_wave_concurrency: None,
                locator: &locator,
                scopes: std::slice::from_ref(&scope),
                fixture: None,
                bindings: None,
                settle_quiet: SETTLE_QUIET,
            },
            &stage,
            false,
        ),
    )
    .await;
    nuclei::time::timeout(Duration::from_secs(30), cluster.shutdown())
        .await
        .unwrap_or_else(|_| {
            panic!(
                "fixture runtime did not stop; stage: {result:?}; event sources: {:?}",
                *ready.borrow()
            )
        });

    let evidence = result.expect("the failed trigger must end the seed wait promptly");
    assert_failure_class(
        evidence.failure_kind,
        OutcomeKind::Runtime,
        crate::EvidenceClass::Fail,
    );
    assert_eq!(evidence.request_id, None);
    assert!(evidence.inference_calls.is_empty());
    assert!(backend.observed_completion_bodies().is_empty());
    let CaptureResult::Documents { rows } = &evidence.captures["trigger"] else {
        panic!("the failed stage must retain its trigger evidence");
    };
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["last_status"], "error");
    assert!(
        rows[0]["last_error"]
            .as_str()
            .is_some_and(|error| error.contains("template:")),
        "{rows:?}"
    );
    assert!(rows[0]["last_fired_source_doc_id"].as_str().is_some());
}

#[nuclei::test(builder = "gents_store::test_support::test_runtime_builder")]
async fn a_request_that_settled_before_its_runtime_exited_keeps_its_outcome() {
    let home = EmbeddedHome::create_temp("settled-then-exit")
        .await
        .unwrap();
    let request_id = "settled-request";
    seed_request(&home, request_id).await;
    let access = ConfigAccess::local(home.node.clone());
    let control = InProcessNodeControl::from_exited(home, watch::channel(None).1);
    let node = NodeHandle::new(
        GraphqlEndpoint::anonymous(control.graphql_url()),
        Box::new(control),
    );
    assert!(!node.is_running());

    nuclei::time::pause();
    let (observed, stopped, cancelled) =
        observe_stage_terminal(&access, &CancellationToken::new(), &node, request_id, None).await;
    nuclei::time::resume();
    assert!(!cancelled);

    let observed = observed.expect("settled request should remain observable after exit");
    assert_eq!(
        observed.terminal_state,
        Some(RequestLifecycleState::Completed)
    );
    assert!(!stopped);

    let evidence = collect_request_evidence_with_access(&access, request_id)
        .await
        .expect("evidence should be gathered after virtual time resumes");
    assert_eq!(
        stage_failure_kind(Some(&observed), true, stopped, &evidence),
        None
    );
    let _ = node.shutdown().await;
}

async fn seed_request(home: &EmbeddedHome, request_id: &str) {
    seed_request_with_state(home, request_id, "completed").await;
}

#[test]
fn settle_cancellation_does_not_erase_decided_stage_subject_failure() {
    assert!(!stage_cancelled(
        false,
        true,
        Some((OutcomeKind::Tool, None))
    ));
    assert!(!stage_cancelled(
        false,
        true,
        Some((OutcomeKind::ModelAcceptance, None))
    ));
    assert!(!stage_cancelled(
        false,
        true,
        Some((OutcomeKind::Provider, Some(crate::ProviderReason::Rejected)))
    ));
    assert!(stage_cancelled(false, true, None));
    assert!(stage_cancelled(
        false,
        true,
        Some((OutcomeKind::Infrastructure, None))
    ));
    assert!(stage_cancelled(
        false,
        true,
        Some((
            OutcomeKind::Provider,
            Some(crate::ProviderReason::Unavailable)
        ))
    ));
    assert!(stage_cancelled(
        true,
        false,
        Some((OutcomeKind::Runtime, None))
    ));
}

#[nuclei::test]
async fn a_continuation_capture_error_populates_failure_detail() {
    use crate::checks::CheckRegistry;
    use crate::runner::executor::TrialEvidence;
    use crate::runner::grade::grade;
    use crate::runner::review::StageReview;
    use gents_documents::{EvalCase, EvalContinuation};
    use gents_inference::test_support::scripted_backend::{
        ScriptedBackend, StreamPlan, StreamResponse,
    };

    let marker = "continuation-capture-error-prompt";
    let backend = ScriptedBackend::start_with_plans(
        "frozen-model",
        vec![StreamPlan::new(
            marker,
            vec![StreamResponse::text("completed first pass")],
        )],
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let (home, spec, agent_did) = Box::pin(
        EmbeddedTrial::new(dir.path(), "continuation-detail")
            .with_spec(|spec| spec.inference.backend["endpoint"] = json!(backend.endpoint()))
            .install(),
    )
    .await;
    let (runtime, _) = Box::pin(boot_runtime(
        &home,
        home.node_identity.clone(),
        DocumentRuntimeOptions::default(),
    ))
    .await
    .unwrap();
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "continuation-detail-session".to_string(),
        home_hint: None,
    };
    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let stage = StageSpec {
        stage_id: "build".to_string(),
        prompt: marker.to_string(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: true,
        continuation: Some(EvalContinuation {
            prompt: "Continue.".to_string(),
            max: 1,
            until: "receipts".to_string(),
        }),
        review_previous: false,
        node: None,
        captures: vec![Capture::Documents {
            name: "receipts".to_string(),
            collection: "SourceReceipt".to_string(),
            filter: json!({"node_did": {"_eq": "$trial"}}),
            fields: vec!["outcome".to_string()],
            signer: false,
            signed_by: None,
            node: None,
        }],
    };
    let (cluster, tenant) = cluster_for_booted(
        home,
        runtime,
        watch::channel(None).1,
        &spec.evaluator_did,
        &dir.path().join("workspace"),
    );

    let evidence = run_stage(
        &spec,
        &StageEnv {
            agent_did: &agent_did,
            peer_agent_dids: &[],
            cancel: &CancellationToken::new(),
            cluster: &cluster,
            tenant: &tenant,
            pooled_wave_concurrency: None,
            locator: &locator,
            scopes: std::slice::from_ref(&scope),
            fixture: None,
            bindings: None,
            settle_quiet: Duration::ZERO,
        },
        &stage,
        false,
    )
    .await;
    cluster.shutdown().await;

    assert_failure_class(
        evidence.failure_kind,
        OutcomeKind::Infrastructure,
        crate::EvidenceClass::NotEvidence,
    );
    let detail = evidence
        .failure_detail
        .clone()
        .expect("continuation capture failure must populate failure_detail");
    assert!(
        detail.contains("receipts") && detail.contains("node_did"),
        "expected detail to name capture and underlying error, got: {detail}"
    );

    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "continuation-detail",
        "split": "train",
        "stages": [{
            "stage_id": "build",
            "prompt": marker,
            "checks": [{
                "check": "captured_rows_count",
                "tier": "acceptance",
                "params": {"name": "receipts", "min": 1}
            }]
        }]
    }))
    .unwrap();
    let summary = StageReview::new(&case).summarize(&evidence);
    assert_eq!(summary["failure_detail"], detail);
    assert_eq!(summary["checks"][0]["detail"], detail);

    let trial = TrialEvidence {
        stages: vec![evidence],
        ..crate::runner::scripted::ScriptedExecutor::not_evidence(&locator.trial_node_did)
    };
    let verdicts = grade(&case, &trial, &CheckRegistry::builtin());
    assert_eq!(verdicts.len(), 1);
    assert_eq!(verdicts[0].kind, OutcomeKind::Infrastructure);
    assert_eq!(verdicts[0].raw["reason_code"], "stage_failed");
    assert_eq!(verdicts[0].raw["detail"], detail);
}

#[nuclei::test]
async fn breaking_fixture_schema_seed_stage_surfaces_model_acceptance_not_not_evidence() {
    let dir = tempfile::tempdir().unwrap();
    let (home, mut spec, _installed) = EmbeddedTrial::new(dir.path(), "seed-schema-incompatible")
        .install()
        .await;
    // Live schema omits the fixture's required `status` field.
    let owner =
        ConfigAccess::local_as(home.node.clone(), ::identity::Did::new(home.did()).unwrap());
    install_schema(&owner, "type FleetOrder { order_id: String }")
        .await
        .unwrap();
    spec.fixtures
        .schemas
        .push("type FleetOrder { order_id: String status: String }".to_owned());
    let stage = StageSpec {
        stage_id: "seed-after-edit".into(),
        prompt: String::new(),
        seed: Some(FixtureDocument {
            collection: "FleetOrder".into(),
            document: json!({"order_id": "ord-1", "status": "open"}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        }),
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let locator = TrialLocator {
        trial_node_did: home.did().to_string(),
        peer_node_dids: Vec::new(),
        session_id: "s".into(),
        home_hint: None,
    };
    let (_ready_tx, ready) = watch::channel(Some(Ok(())));
    let scope = TrialScopeHandle::new(crate::runner::embedded::executor::scope::TrialScope::new(
        home.did(),
        &locator.session_id,
    ));
    let (cluster, tenant) = cluster_for_exited(home, ready, &spec.evaluator_did, Path::new("."));
    let cancel = CancellationToken::new();
    let stage_env = StageEnv {
        agent_did: "did:test:unselected",
        peer_agent_dids: &[],
        cancel: &cancel,
        cluster: &cluster,
        tenant: &tenant,
        pooled_wave_concurrency: None,
        locator: &locator,
        scopes: std::slice::from_ref(&scope),
        fixture: None,
        bindings: None,
        settle_quiet: SETTLE_QUIET,
    };
    let post_prompt = run_stage(&spec, &stage_env, &stage, true).await;
    assert_failure_class(
        post_prompt.failure_kind,
        OutcomeKind::ModelAcceptance,
        crate::EvidenceClass::Fail,
    );
    assert!(
        post_prompt
            .failure_detail
            .as_deref()
            .is_some_and(|detail| detail.contains("FleetOrder") && detail.contains("status")),
        "{:?}",
        post_prompt.failure_detail
    );

    // Pre-prompt incompatibility cannot be the subject's fault -> Infrastructure (not_evidence).
    let pre_prompt = run_stage(&spec, &stage_env, &stage, false).await;
    assert_failure_class(
        pre_prompt.failure_kind,
        OutcomeKind::Infrastructure,
        crate::EvidenceClass::NotEvidence,
    );
    cluster.shutdown().await;
}
