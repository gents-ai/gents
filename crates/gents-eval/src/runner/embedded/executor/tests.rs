use super::evidence::trial_usage_with_access;
use super::install::{install, read_pack};
use super::scope::TrialScope;
use super::*;
use crate::runner::executor::{InferenceBinding, StageSpec};
use crate::OutcomeKind;
use gents_pack::pack::digest_declared_assets;
use gents_store::graphql::escape_graphql_string;
use gents_store::identity::NodeIdentity;
use serde_json::{json, Value};

pub(super) fn bind_test_evaluator(
    spec: &mut TrialSpec,
    home: &mut EmbeddedHome,
) -> std::sync::Arc<gents_store::identity::KeyIdentity> {
    let identity = super::super::home::bind_test_evaluator(home);
    spec.evaluator_did = identity.did().to_owned();
    identity
}

type PackWriter<'a> = Box<dyn Fn(&Path) + 'a>;
type SpecEdit<'a> = Box<dyn Fn(&mut TrialSpec) + 'a>;

/// The embedded trial a test asks for: its pack, definition and home, built
/// from `directory` (the pack at `pack`, the workspace at `workspace`) under
/// `name`.
pub(super) struct EmbeddedTrial<'a> {
    directory: &'a Path,
    name: &'a str,
    retained_home: Option<PathBuf>,
    write_pack: Option<PackWriter<'a>>,
    edit_spec: Option<SpecEdit<'a>>,
    core_pack_archives: Vec<(String, Vec<u8>)>,
}

impl<'a> EmbeddedTrial<'a> {
    pub(super) fn new(directory: &'a Path, name: &'a str) -> Self {
        Self {
            directory,
            name,
            retained_home: None,
            write_pack: None,
            edit_spec: None,
            core_pack_archives: Vec::new(),
        }
    }

    pub(super) fn retained_at(self, home_dir: PathBuf) -> Self {
        Self {
            retained_home: Some(home_dir),
            ..self
        }
    }

    pub(super) fn with_pack(self, write_pack: impl Fn(&Path) + 'a) -> Self {
        Self {
            write_pack: Some(Box::new(write_pack)),
            ..self
        }
    }

    /// The pack under `directory/pack` is already written; the trial digests it as is.
    pub(super) fn with_prepared_pack(self) -> Self {
        Self {
            write_pack: Some(Box::new(|_| {})),
            ..self
        }
    }

    pub(super) fn with_spec(self, edit_spec: impl Fn(&mut TrialSpec) + 'a) -> Self {
        Self {
            edit_spec: Some(Box::new(edit_spec)),
            ..self
        }
    }

    pub(super) fn with_core_pack_archives(
        self,
        core_pack_archives: Vec<(String, Vec<u8>)>,
    ) -> Self {
        Self {
            core_pack_archives,
            ..self
        }
    }

    /// The trial's home and definition, bound to a fresh evaluator identity;
    /// the subject's agent is not installed.
    pub(super) async fn bind(&self) -> (EmbeddedHome, TrialSpec) {
        let pack_dir = self.directory.join("pack");
        match &self.write_pack {
            Some(write_pack) => write_pack(&pack_dir),
            None => write_slot_pack(&pack_dir, "gents:inference-slot:primary"),
        }
        std::fs::create_dir_all(self.directory.join("workspace")).unwrap();
        let mut spec = TrialSpec {
            pack_digest: materialized_digest(&pack_dir),
            pack_dir,
            agent_slot: "subject".into(),
            inference: frozen_binding(json!("frozen-profile")),
            ..TrialSpec::empty_for_tests(self.name)
        };
        if let Some(edit_spec) = &self.edit_spec {
            edit_spec(&mut spec);
        }
        let mut home = match &self.retained_home {
            Some(path) => EmbeddedHome::create_retained(path).await.unwrap(),
            None => EmbeddedHome::create_temp(self.name).await.unwrap(),
        };
        bind_test_evaluator(&mut spec, &mut home);
        (home, spec)
    }

    pub(super) async fn install(&self) -> (EmbeddedHome, TrialSpec, String) {
        let (home, spec) = self.bind().await;
        let archives: Vec<(&str, &[u8])> = self
            .core_pack_archives
            .iter()
            .map(|(coordinate, bytes)| (coordinate.as_str(), bytes.as_slice()))
            .collect();
        let installed = install(
            &spec,
            &home,
            &self.directory.join("workspace"),
            &archives,
            Isolation::Embedded,
        )
        .await
        .unwrap();
        (home, spec, installed.agent_did)
    }
}

pub(super) async fn configured_trial(
    directory: &Path,
    name: &str,
) -> (EmbeddedHome, TrialSpec, String) {
    EmbeddedTrial::new(directory, name).install().await
}

pub(super) fn assert_failure_class(
    observed: Option<OutcomeKind>,
    kind: OutcomeKind,
    class: crate::EvidenceClass,
) {
    assert_eq!(observed, Some(kind));
    assert_eq!(crate::classify(kind, None), class);
}

#[test]
fn a_trial_ceiling_grants_bash_only_when_the_definition_asks_for_it() {
    let runs_dir = Path::new("/eval/home/eval/runs");
    let trial_dir = Path::new("/eval/home/eval/runs/r/trials/t");
    let workspace = Path::new("/eval/home/eval/runs/r/trials/t/workspace");
    for isolation in [Isolation::Embedded, Isolation::Contained] {
        let without = trial_tool_ceiling(workspace, runs_dir, trial_dir, false, isolation, None);
        assert_eq!(
            (without.file_tools(), without.bash(), without.root()),
            (FileToolMode::ReadWrite, BashMode::Off, Some(workspace)),
            "{isolation:?}"
        );
        for expected in [
            Path::new("/opt/gents/src"),
            Path::new("/slot"),
            Path::new("/overrides"),
            Path::new("/launcher"),
            Path::new("/eval/home/definitions"),
            Path::new("/eval/home/data"),
            Path::new("/eval/home/keys"),
            Path::new("/eval/home/eval/runs/r/definition.json"),
            Path::new("/eval/home/eval/runs/r/run.json"),
            Path::new("/eval/home/eval/runs/r/progress.json"),
            Path::new("/eval/home/eval/runs/r/report.json"),
        ] {
            assert!(
                without
                    .denied_read_paths()
                    .iter()
                    .any(|path| path == expected),
                "missing denied read path {} in {:?}",
                expected.display(),
                without.denied_read_paths()
            );
        }
    }
    let with = trial_tool_ceiling(
        workspace,
        runs_dir,
        trial_dir,
        true,
        Isolation::Embedded,
        None,
    );
    assert_eq!(
        (with.file_tools(), with.bash(), with.root()),
        (
            FileToolMode::ReadWrite,
            BashMode::Unrestricted,
            Some(workspace)
        )
    );
    assert_eq!(
        gents_tools::test_support::tool_policy(&with)
            .bash
            .execution_mode,
        CommandExecutionMode::WorkspaceWrite
    );
}

#[test]
fn wave_denied_read_paths_unions_all_participating_run_dirs_without_blocking_wave_dir() {
    let runs_dir = Path::new("/eval/home/eval/runs");
    let home_dir = Path::new("/eval/home/eval/runs/_pooled_waves/homes/batch-1-r00-wave-000-abcd");
    let workspace_dir =
        Path::new("/eval/home/eval/runs/_pooled_waves/workspaces/batch-1-r00-wave-000-abcd");
    let mut trial_a = TrialSpec::empty_for_tests("trial-a");
    trial_a.trial_dir = PathBuf::from("/eval/home/eval/runs/run-a/trials/trial-a");
    let mut trial_b = TrialSpec::empty_for_tests("trial-b");
    trial_b.trial_dir = PathBuf::from("/eval/home/eval/runs/run-b/trials/trial-b");
    let mut trial_a2 = TrialSpec::empty_for_tests("trial-a2");
    trial_a2.trial_dir = PathBuf::from("/eval/home/eval/runs/run-a/trials/trial-a2");

    let denied = wave_denied_read_paths(
        runs_dir,
        home_dir,
        workspace_dir,
        &[trial_a, trial_b, trial_a2],
    );
    for expected in [
        Path::new("/opt/gents/src"),
        Path::new("/eval/home/definitions"),
        Path::new("/eval/home/data"),
        Path::new("/eval/home/keys"),
        Path::new("/eval/home/eval/runs/_pooled_waves/homes"),
        home_dir,
        Path::new("/eval/home/eval/runs/run-a"),
        Path::new("/eval/home/eval/runs/run-b"),
    ] {
        assert!(
            denied.iter().any(|path| path == expected),
            "missing denied path {} in {denied:?}",
            expected.display()
        );
    }
    assert!(
        !denied.iter().any(|path| workspace_dir.starts_with(path)),
        "wave workspace_dir must never be blocked by denied_read_paths: {denied:?}"
    );
}

#[nuclei::test]
async fn only_a_contained_trial_runs_the_bash_its_definition_asks_for_unsandboxed() {
    let runs_dir = Path::new("/runs");
    let trial_dir = Path::new("/runs/r/trials/t");
    let workspace = Path::new("/runs/r/trials/t/workspace");
    let contained = trial_tool_ceiling(
        workspace,
        runs_dir,
        trial_dir,
        true,
        Isolation::Contained,
        None,
    );
    assert_eq!(
        (contained.bash(), contained.root()),
        (BashMode::Unrestricted, Some(workspace))
    );
    assert_eq!(
        gents_tools::test_support::tool_policy(&contained)
            .bash
            .execution_mode,
        CommandExecutionMode::Unrestricted
    );

    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        PathBuf::from("/runs"),
        gents_store::test_support::test_edge(),
    );
    assert_eq!(TrialExecutor::isolation(&executor), Isolation::Embedded);
    assert_eq!(
        TrialExecutor::isolation(&executor.contained()),
        Isolation::Contained
    );
}

#[nuclei::test]
async fn a_declared_slot_the_binding_cannot_fill_is_infrastructure() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let pack_dir = runs_dir
        .join("run-1")
        .join("cells")
        .join("base")
        .join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let mut spec = TrialSpec {
        pack_digest: materialized_digest(&pack_dir),
        pack_dir,
        agent_slot: "subject".into(),
        inference: frozen_binding(Value::Null),
        node_count: 1,
        trial_dir: runs_dir.join("run-1").join("trials").join("t1"),
        ..TrialSpec::empty_for_tests("t1")
    };

    let mut home = EmbeddedHome::create_temp("unbindable-slot").await.unwrap();
    let evaluator = bind_test_evaluator(&mut spec, &mut home);
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir.clone(),
        gents_store::test_support::test_edge(),
    )
    .with_evaluator_identity(
        evaluator.clone(),
        evaluator.client_signing_capability().unwrap(),
    );
    let error = install(
        &spec,
        &home,
        &dir.path().join("workspace"),
        &[],
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    let reason = format!("{error:#}");
    assert!(
        reason.contains("inference slots") && reason.contains("profile_id"),
        "{reason}"
    );
    home.node.shutdown().await.expect("shutdown node");

    executor.provision(&spec).await;
    let evidence = executor.execute(&spec, CancellationToken::new()).await;
    assert!(evidence.stages.is_empty(), "{:?}", evidence.stages);
    assert_eq!(evidence.anchor.requests, 0);
}

pub(super) fn materialized_digest(pack_dir: &Path) -> String {
    let (manifest, assets) = read_pack(pack_dir).unwrap();
    digest_declared_assets(&manifest, |path| {
        assets.get(path).map(Vec::as_slice).context("missing asset")
    })
    .unwrap()
}

pub(super) fn frozen_binding(profile_id: Value) -> InferenceBinding {
    let mut profile = json!({
        "node_did": "did:key:frozen",
        "backend_id": "frozen-backend",
        "model_name": "frozen-model",
    });
    if !profile_id.is_null() {
        profile["profile_id"] = profile_id;
    }
    InferenceBinding {
        profile,
        backend: json!({
            "node_did": "did:key:frozen",
            "backend_id": "frozen-backend",
            "name": "Frozen backend",
            "provider_kind": "OpenAiCompatible",
            "endpoint": "http://127.0.0.1:1/v1",
            "auth": {"kind": "unauthenticated"},
        }),
        sampling: None,
        execution: None,
        retry_policy: None,
        seed: 7,
    }
}

pub(super) fn write_slot_pack(root: &Path, inference_profile_id: &str) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("README.md"), "# slot fixture\n").unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "slot_fixture",
            "version": "1.0.0",
            "description": "A pack whose agent references an inference slot.",
            "authors": ["gents-ai contributors"],
            "assets": ["README.md", "pack_config.json"],
            "config": "pack_config.json",
            "inference_slots": [{
                "name": "primary",
                "description": "Runs the subject agent.",
                "agents": ["subject"],
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "agents": [{
                "agent_slot": "subject",
                "display_name": "Subject",
                "inference_profile_id": inference_profile_id,
            }],
        }))
        .unwrap(),
    )
    .unwrap();
}

#[nuclei::test]
async fn provision_then_execute_on_a_bad_pack_digest_is_infrastructure() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let pack_dir = runs_dir
        .join("run-1")
        .join("cells")
        .join("base")
        .join("pack");
    write_minimal_pack(&pack_dir);
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir.clone(),
        gents_store::test_support::test_edge(),
    );
    let spec = TrialSpec {
        pack_dir,
        pack_digest: "sha256:wrong".to_string(),
        node_count: 1,
        trial_dir: runs_dir.join("run-1").join("trials").join("t1"),
        ..TrialSpec::empty_for_tests("t1")
    };

    let (manifest, assets) = read_pack(&spec.pack_dir).unwrap();
    let materialized = digest_declared_assets(&manifest, |path| {
        assets.get(path).map(Vec::as_slice).context("missing asset")
    })
    .unwrap();
    assert!(materialized.starts_with("sha256:"));
    assert_ne!(materialized, spec.pack_digest);

    let locator = executor.provision(&spec).await;
    assert!(locator.trial_node_did.starts_with("did:"));
    assert_eq!(locator.home_hint.as_deref(), Some("run-1/trials/t1"));
    assert!(spec.trial_dir.join("workspace").is_dir());

    let evidence = executor.execute(&spec, CancellationToken::new()).await;
    assert_eq!(evidence.locator.trial_node_did, locator.trial_node_did);
    assert!(evidence.stages.is_empty());
    assert_eq!(evidence.anchor.requests, 0);

    let reopened = EmbeddedHome::open_retained(&spec.trial_dir.join("home"))
        .await
        .expect("the trial home survives the close");
    assert_eq!(reopened.did(), locator.trial_node_did);
    reopened.node.shutdown().await.expect("shutdown node");
}

#[nuclei::test]
async fn trial_usage_includes_child_requests_and_preserves_unknown_tokens() {
    use gents_store::config_client::ConfigAccess;
    use gents_store::graphql::created_doc_id;

    let home = EmbeddedHome::create_temp("trial-total-usage")
        .await
        .unwrap();
    let node_did = escape_graphql_string(home.did());
    let stage_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage_stage_req", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "stage-req", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "trial-agent", session_id: "trial-session", content: "x", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let stage_doc = created_doc_id(&stage_req, "AgentRequest").unwrap();
    let child_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage_child_req", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "child-req", purpose: "normal", node_did: "{node_did}", requester_did: "trial-agent", agent_did: "clerk-agent", session_id: "delegated-session", caused_by_parent_request_id: "stage-req", caused_by_parent_request_doc_id: "{stage_doc}", content: "y", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-01-01T00:00:01Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let child_doc = created_doc_id(&child_req, "AgentRequest").unwrap();
    let foreign_req = ConfigAccess::write_local(
        &home.node,
        "eval.test.usage_foreign_req", &gents_store::test_support::filed_rows(&home.node, &format!(
            r#"mutation {{ create_AgentRequest(input: {{ request_id: "foreign-req", purpose: "normal", node_did: "{node_did}", requester_did: "did:key:foreign", agent_did: "foreign-agent", session_id: "foreign-session", content: "z", execution_origin: "interactive", lifecycle_state: "completed", created_at: "2026-01-01T00:00:02Z" }}) {{ _docID }} }}"#
        )).await,
    )
    .await
    .unwrap();
    let foreign_doc = created_doc_id(&foreign_req, "AgentRequest").unwrap();

    for (id, req_id, req_doc, input, output) in [
        ("stage-call", "stage-req", stage_doc.as_str(), 11, 7),
        ("automation-call", "child-req", child_doc.as_str(), 101, 13),
        (
            "foreign-call",
            "foreign-req",
            foreign_doc.as_str(),
            9000,
            900,
        ),
    ] {
        let id = escape_graphql_string(id);
        let req_id = escape_graphql_string(req_id);
        let req_doc = escape_graphql_string(req_doc);
        ConfigAccess::write_local(
            &home.node,
            "eval.test.usage",
            &gents_store::test_support::filed_rows(&home.node, &format!(r#"mutation {{ create_InferenceCall(input: {{ call_id: "{id}", request_id: "{req_id}", request_doc_id: "{req_doc}", node_did: "{node_did}", call_seq: 0, call_state: "completed", prompt_tokens: {input}, completion_tokens: {output} }}) {{ _docID }} }}"#)).await,
        )
        .await
        .unwrap();
    }
    let access = ConfigAccess::local(home.node.clone());
    let mut scope = TrialScope::new(home.did(), "trial-session");
    scope.stage_request_ids.insert("stage-req".into());
    let total = trial_usage_with_access(&access, &scope).await.unwrap();
    assert_eq!(total.input_tokens, Some(112));
    assert_eq!(total.output_tokens, Some(20));

    let child_doc_escaped = escape_graphql_string(&child_doc);
    ConfigAccess::write_local(
        &home.node,
        "eval.test.usage_missing",
        &gents_store::test_support::filed_rows(&home.node, &format!(r#"mutation {{ create_InferenceCall(input: {{ call_id: "unreported", request_id: "child-req", request_doc_id: "{child_doc_escaped}", node_did: "{node_did}", call_seq: 1, call_state: "failed", prompt_tokens: null, completion_tokens: 3 }}) {{ _docID }} }}"#)).await,
    )
    .await
    .unwrap();
    let total = trial_usage_with_access(&access, &scope).await.unwrap();
    assert_eq!(total.input_tokens, None);
    assert_eq!(total.output_tokens, Some(23));
    close(home).await;
}

#[nuclei::test]
async fn recollect_preserves_missing_terminal_evidence_as_infrastructure() {
    let cases: Vec<Value> = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../gents/tests/fixtures/eval_request_outcome.json"
    )))
    .unwrap();
    let case = cases
        .iter()
        .find(|case| {
            case["state"].is_null()
                && case["deadline"] == false
                && case["request_reason"].is_null()
                && case["inference_reason"].is_null()
                && case["inference_failed"] == false
                && case["tool_failed"] == false
        })
        .unwrap();
    let expected = OutcomeKind::parse(case["outcome"].as_str().unwrap()).unwrap();
    let runs = tempfile::tempdir().unwrap();
    let trial_dir = runs.path().join("trial");
    let pack_dir = trial_dir.join("pack");
    write_slot_pack(&pack_dir, "gents:inference-slot:primary");
    let workspace = trial_dir.join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    let mut spec = TrialSpec {
        pack_digest: materialized_digest(&pack_dir),
        pack_dir,
        agent_slot: "subject".into(),
        inference: frozen_binding(json!("frozen-profile")),
        ..TrialSpec::empty_for_tests("recollect")
    };
    let mut home = EmbeddedHome::create_retained(&trial_dir.join("home"))
        .await
        .unwrap();
    let evaluator = bind_test_evaluator(&mut spec, &mut home);
    let agent_did = install(&spec, &home, &workspace, &[], Isolation::Embedded)
        .await
        .unwrap()
        .agent_did;
    let locator = TrialLocator {
        trial_node_did: home.did().to_owned(),
        peer_node_dids: Vec::new(),
        session_id: "s-1".into(),
        home_hint: Some("trial".into()),
    };
    let stage = StageSpec {
        stage_id: "retained".into(),
        prompt: "x".into(),
        seed: None,
        expect_fire: true,
        deadline_secs: None,
        settle: false,
        continuation: None,
        review_previous: false,
        node: None,
        captures: Vec::new(),
    };
    let client = home.client_access(&spec.evaluator_did).unwrap();
    super::submit::submit_stage(
        &client,
        evaluator.as_ref(),
        &locator.trial_node_did,
        &locator.session_id,
        &agent_did,
        &stage,
        "retained-processing",
    )
    .await
    .unwrap();
    let agents = client
        .execute("{ Agent { agent_did creation_nonce } }")
        .await
        .unwrap();
    let binding: gents_protocol::agent_identity::AgentIdentityBinding = serde_json::from_value(
        agents["data"]["Agent"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["agent_did"] == agent_did)
            .unwrap()
            .clone(),
    )
    .unwrap();
    let agent =
        gents_store::identity::resolve_agent_identity(home.node_identity.as_ref(), &binding)
            .unwrap();
    let agent_access = gents_store::config_client::ConfigAccess::local_managed_agent(
        home.node.clone(),
        ::identity::Did::new(&agent_did).unwrap(),
        agent.as_ref(),
    )
    .unwrap();
    let response = agent_access.execute(&format!(
        r#"{{ AgentRequest(filter: {{request_id: {{_eq: "retained-processing"}}}}) {{ {} }} }}"#,
        gents_protocol::row::AGENT_REQUEST_FIELDS,
    )).await.unwrap();
    let row: gents_protocol::row::AgentRequestRow =
        serde_json::from_value(response["data"]["AgentRequest"][0].clone()).unwrap();
    let request = row.try_into().unwrap();
    let mut lifecycle = gents_session::test_support::admitted_client_lifecycle(
        home.node.clone(),
        home.node_identity.clone(),
        &request,
        agent.as_ref(),
    )
    .await
    .unwrap();
    assert_eq!(
        lifecycle.claim_with_identity().await.unwrap(),
        gents_session::request::lifecycle::ClaimOutcome::Claimed
    );
    drop(lifecycle);
    drop(agent_access);
    gents_observe::goal::project_session_goal(
        &home.node,
        &home.node_identity,
        &agent,
        &locator.session_id,
        Some(&spec.evaluator_did),
    )
    .await
    .unwrap();
    super::submit::submit_stage(
        &client,
        evaluator.as_ref(),
        &locator.trial_node_did,
        &locator.session_id,
        &agent_did,
        &stage,
        "retained-pending",
    )
    .await
    .unwrap();
    let subject = crate::runner::subject_binding::SubjectAgent {
        slot: "subject".into(),
        agent_did,
    };
    crate::runner::view::write_evidence_record(
        &runs.path().join("trial"),
        &crate::runner::view::EvidenceRecord {
            evidence_digest: "retained".into(),
            subject_agent: Some(subject.clone()),
            evaluator_did: Some(spec.evaluator_did.clone()),
            harness_backend_id: None,
            harness_profile_id: None,
            anchor: crate::Anchor {
                terminal_states: vec![],
                requests: 2,
                inference_calls: 0,
            },
            ended_at: None,
            live: None,
            goal: vec![],
            trial_scope: None,
            pooled: None,
        },
    )
    .unwrap();
    close(home).await;

    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs.path().to_owned(),
        gents_store::test_support::test_edge(),
    )
    .with_evaluator_identity(
        evaluator.clone(),
        evaluator.client_signing_capability().unwrap(),
    );
    let capture = Capture::Documents {
        name: "subject-requests".into(),
        collection: "AgentRequest".into(),
        filter: json!({"agent_did":{"_eq":"gents:agent-slot:subject"}, "requester_did":{"_eq":"$evaluator"}}),
        fields: vec!["request_id".into()],
        signer: false,
        signed_by: None,
        node: None,
    };
    let evidence = executor.recollect(&locator, &[capture]).await.unwrap();
    assert_eq!(evidence.stages.len(), 2);
    assert!(evidence.anchor.terminal_states.is_empty());
    for stage in evidence.stages {
        assert_eq!(stage.subject_agent.as_ref(), Some(&subject));
        let crate::runner::CaptureResult::Documents { rows } = &stage.captures["subject-requests"]
        else {
            panic!("subject capture")
        };
        assert_eq!(rows.len(), 2);
        assert_eq!(
            serde_json::to_value(stage.terminal_state).unwrap(),
            case["observed_terminal_state"]
        );
        assert_eq!(stage.failure_kind, Some(expected));
        assert_eq!(stage.provider_reason, None);
    }
}

#[nuclei::test]
async fn recollect_refuses_a_home_hint_outside_the_runs_directory() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let outside = dir.path().join("outside");
    let mut home = EmbeddedHome::create_retained(&outside.join("home"))
        .await
        .unwrap();
    let mut spec = TrialSpec::empty_for_tests("recollect-paths");
    let evaluator = bind_test_evaluator(&mut spec, &mut home);
    super::install::grant_trial_operations(&home, &spec.evaluator_did)
        .await
        .unwrap();
    let node_did = home.did().to_owned();
    crate::runner::view::write_evidence_record(
        &outside,
        &crate::runner::view::EvidenceRecord {
            evidence_digest: "retained".into(),
            subject_agent: None,
            evaluator_did: Some(spec.evaluator_did.clone()),
            harness_backend_id: None,
            harness_profile_id: None,
            anchor: crate::Anchor {
                terminal_states: vec![],
                requests: 0,
                inference_calls: 0,
            },
            ended_at: None,
            live: None,
            goal: vec![],
            trial_scope: None,
            pooled: None,
        },
    )
    .unwrap();
    close(home).await;
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir.clone(),
        gents_store::test_support::test_edge(),
    )
    .with_evaluator_identity(
        evaluator.clone(),
        evaluator.client_signing_capability().unwrap(),
    );
    let locator = |hint: &str| TrialLocator {
        trial_node_did: node_did.clone(),
        peer_node_dids: Vec::new(),
        session_id: "s-1".to_string(),
        home_hint: Some(hint.to_string()),
    };
    for hint in ["../outside", outside.to_str().unwrap()] {
        assert!(
            executor.recollect(&locator(hint), &[]).await.is_none(),
            "{hint}"
        );
    }
    std::fs::create_dir_all(&runs_dir).unwrap();
    std::fs::rename(&outside, runs_dir.join("inside")).unwrap();
    assert!(executor.recollect(&locator("inside"), &[]).await.is_some());
}

#[cfg(unix)]
#[nuclei::test]
async fn recollect_refuses_a_home_hint_that_resolves_outside_the_runs_directory() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let outside = dir.path().join("outside");
    close(
        EmbeddedHome::create_retained(&outside.join("home"))
            .await
            .unwrap(),
    )
    .await;
    std::fs::create_dir_all(runs_dir.join("real")).unwrap();
    std::os::unix::fs::symlink(&outside, runs_dir.join("linked")).unwrap();
    std::os::unix::fs::symlink(outside.join("home"), runs_dir.join("real").join("home")).unwrap();
    close(
        EmbeddedHome::create_retained(&runs_dir.join("ws").join("home"))
            .await
            .unwrap(),
    )
    .await;
    std::os::unix::fs::symlink(&outside, runs_dir.join("ws").join("workspace")).unwrap();
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir,
        gents_store::test_support::test_edge(),
    );
    for hint in ["linked", "real", "ws"] {
        let locator = TrialLocator {
            trial_node_did: "did:key:zAny".to_string(),
            peer_node_dids: Vec::new(),
            session_id: "s-1".to_string(),
            home_hint: Some(hint.to_string()),
        };
        assert!(executor.recollect(&locator, &[]).await.is_none(), "{hint}");
    }
}

#[nuclei::test]
async fn discarding_is_a_send_future() {
    fn assert_send<T>(_: T)
    where
        T: Send,
    {
    }
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        PathBuf::new(),
        gents_store::test_support::test_edge(),
    );
    assert_send(executor.discard("t1"));
}

#[nuclei::test]
async fn a_discarded_trial_is_forgotten_and_executes_as_unprovisioned() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir.clone(),
        gents_store::test_support::test_edge(),
    );
    let spec = TrialSpec {
        node_count: 1,
        trial_dir: runs_dir.join("run-1").join("trials").join("t1"),
        ..TrialSpec::empty_for_tests("t1")
    };

    let locator = executor.provision(&spec).await;
    assert!(locator.trial_node_did.starts_with("did:"));
    executor.discard(&spec.trial_id).await;

    let evidence = executor.execute(&spec, CancellationToken::new()).await;
    assert_eq!(evidence.locator.trial_node_did, "did:unprovisioned");
    assert!(evidence.stages.is_empty());
}

#[nuclei::test]
async fn workspace_override_is_isolated_to_a_single_trial() {
    let dir = tempfile::tempdir().unwrap();
    let override_dir = dir.path().join("workspace");
    let first_dir = dir.path().join("runs/r1/trials/t1");
    let second_dir = dir.path().join("runs/r1/trials/t2");

    let default_executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        dir.path().join("runs"),
        gents_store::test_support::test_edge(),
    );
    assert_eq!(
        default_executor.workspace_dir_for_trial("t1", &first_dir),
        first_dir.join("workspace")
    );

    let overridden = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        dir.path().join("runs"),
        gents_store::test_support::test_edge(),
    )
    .with_trial_workspace(override_dir.clone());
    assert_eq!(
        overridden.workspace_dir_for_trial("t1", &first_dir),
        override_dir
    );
    assert_eq!(
        overridden.workspace_dir_for_trial("t1", &first_dir),
        override_dir
    );
    assert_eq!(
        overridden.workspace_dir_for_trial("t2", &second_dir),
        second_dir.join("workspace")
    );
}

pub(super) async fn seed_trigger(
    home: &EmbeddedHome,
    trigger_id: &str,
    status: &str,
    error: Option<&str>,
    last_attempt_at: &str,
) {
    let node_did = escape_graphql_string(home.did());
    let trigger_id = escape_graphql_string(trigger_id);
    let status = escape_graphql_string(status);
    let last_attempt_at = escape_graphql_string(last_attempt_at);
    let last_error = error.map_or("null".to_string(), |error| {
        format!("\"{}\"", escape_graphql_string(error))
    });
    let mutation = format!(
        r#"mutation {{ create_Trigger(input: {{ trigger_id: "{trigger_id}", node_did: "{node_did}", task_id: "task", enabled: true, last_status: "{status}", last_error: {last_error}, last_attempt_at: "{last_attempt_at}" }}) {{ _docID }} }}"#
    );
    gents_store::config_client::ConfigAccess::write_local(
        &home.node,
        "eval.test.trigger",
        &mutation,
    )
    .await
    .unwrap();
}

pub(super) async fn seed_request_with_state(home: &EmbeddedHome, request_id: &str, state: &str) {
    let node_did = escape_graphql_string(home.did());
    let request_id = escape_graphql_string(request_id);
    let state = escape_graphql_string(state);
    let mutation = format!(
        r#"mutation {{ create_AgentRequest(input: {{ request_id: "{request_id}", purpose: "normal", node_did: "{node_did}", requester_did: "{node_did}", agent_did: "seeded-agent", session_id: "s-1", content: "x", execution_origin: "interactive", lifecycle_state: "{state}", created_at: "2026-01-01T00:00:00Z" }}) {{ _docID }} }}"#
    );
    let response = home
        .node
        .execute(&gents_store::test_support::filed_rows(&home.node, &mutation).await)
        .await;
    assert!(response.errors.is_empty(), "{:?}", response.errors);
}

fn write_minimal_pack(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "digest_fixture",
            "version": "1.0.0",
            "description": "A pack that loads, so only the digest can disagree.",
            "authors": ["gents-ai contributors"],
            "assets": ["pack_config.json"],
            "config": "pack_config.json",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({})).unwrap(),
    )
    .unwrap();
}

/// A subject whose agent is an Engineer that may install packs: the grant a
/// trial's core packs are installed through.
pub(super) fn write_engineer_pack(root: &Path) {
    std::fs::create_dir_all(root).unwrap();
    std::fs::write(root.join("README.md"), "# engineer fixture\n").unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1,
            "name": "engineer_fixture",
            "version": "1.0.0",
            "description": "An Engineer that installs packs.",
            "authors": ["gents-ai contributors"],
            "assets": ["README.md", "pack_config.json"],
            "config": "pack_config.json",
            "inference_slots": [{
                "name": "primary",
                "description": "Runs the subject agent.",
                "agents": ["subject"],
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "agents": [{
                "agent_slot": "subject",
                "display_name": "Subject",
                "context_id": "subject-context",
                "inference_profile_id": "gents:inference-slot:primary",
                "tags": [gents_tools::builtin::self_config::ENGINEER_AGENT_TAG],
            }],
            "contexts": [{
                "context_id": "subject-context",
                "system_prompt": "Work.",
                "tools_id": "subject-tools",
            }],
            "tools": [{
                "tools_id": "subject-tools",
                "host": {"files": {"mode": "ReadWrite"}, "bash": {"mode": "Off"}},
                "self_config": gents_tools::builtin::self_config::engineer_self_config(),
            }],
        }))
        .unwrap(),
    )
    .unwrap();
}

/// A release archive for the core pack `gents/<name>` that ships one skill,
/// `core-<name>`, written under `dir`.
pub(super) fn core_pack_archive(dir: &Path, name: &str) -> Vec<u8> {
    let root = dir.join(name);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("README.md"), "# core pack fixture\n").unwrap();
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&json!({
            "manifest_version": 1, "name": name, "namespace": "gents",
            "version": "1.0.0", "description": "A core pack fixture",
            "authors": ["tests"], "tags": [],
            "assets": ["README.md", "pack_config.json"], "dependencies": [],
            "config": "pack_config.json",
        }))
        .unwrap(),
    )
    .unwrap();
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec(&json!({
            "skills": [{"skill_id": format!("core-{name}"),
                "node_did": "${GENTS_PACK_NODE_DID}", "name": name,
                "description": "A core skill.", "instructions": "Use it."}],
        }))
        .unwrap(),
    )
    .unwrap();
    let mut bytes = Vec::new();
    gents_pack::pack::archive::write_pack(&root, &mut bytes).unwrap();
    bytes
}

/// A core pack the trial cannot install leaves the trial without evidence,
/// which grades as infrastructure, never as the subject's failure; the
/// install's own error names what the build lacks.
#[nuclei::test]
async fn a_core_pack_the_build_does_not_carry_fails_the_trial_as_infrastructure() {
    let dir = tempfile::tempdir().unwrap();
    let runs_dir = dir.path().join("runs");
    let pack_dir = runs_dir
        .join("run-1")
        .join("cells")
        .join("base")
        .join("pack");
    write_engineer_pack(&pack_dir);
    let mut spec = TrialSpec {
        pack_digest: materialized_digest(&pack_dir),
        pack_dir,
        agent_slot: "subject".into(),
        inference: frozen_binding(json!("frozen-profile")),
        core_packs: vec!["gents/pack_builder".into()],
        node_count: 1,
        trial_dir: runs_dir.join("run-1").join("trials").join("t1"),
        ..TrialSpec::empty_for_tests("t1")
    };
    let mut home = EmbeddedHome::create_temp("uncarried-core-pack")
        .await
        .unwrap();
    let evaluator = bind_test_evaluator(&mut spec, &mut home);
    let error = install(
        &spec,
        &home,
        &dir.path().join("workspace"),
        &[],
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    let reason = format!("{error:#}");
    assert!(
        reason.contains("gents/pack_builder") && reason.contains("carries no"),
        "{reason}"
    );
    home.node.shutdown().await.expect("shutdown node");

    let executor = EmbeddedExecutor::new(
        DocumentRuntimeOptions::default(),
        runs_dir,
        gents_store::test_support::test_edge(),
    )
    .with_evaluator_identity(
        evaluator.clone(),
        evaluator.client_signing_capability().unwrap(),
    )
    .with_core_pack_archives(&[]);
    executor.provision(&spec).await;
    let evidence = executor.execute(&spec, CancellationToken::new()).await;
    assert!(evidence.stages.is_empty(), "{:?}", evidence.stages);
    assert_eq!(evidence.anchor.requests, 0);
}
