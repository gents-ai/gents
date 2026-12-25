use anyhow::Context;
use gents_store::identity::NodeIdentity;
use gents_store::node_scope::ContextCalls as _;
use serde_json::{json, Value};
use std::sync::Arc;
use tempfile::TempDir;

use super::snapshot::DEFINITION_FILE;
use super::*;
use crate::invalidate_run;
use crate::runner::embedded::EmbeddedHome;
use crate::scoring::PILOT_PURPOSE;
use gents_documents::apply_desired_state_plan;
use gents_documents::EvalSplit;
use gents_documents::{
    read_desired_state_record_in_txn, DesiredStateApplyDocument, DesiredStateApplyPlan,
};

pub(crate) struct Launching {
    home: EmbeddedHome,
    pub(crate) access: ConfigAccess,
    dirs: TempDir,
}

impl Launching {
    pub(crate) async fn new() -> Self {
        let mut home = EmbeddedHome::create_temp("freeze").await.unwrap();
        let dirs = tempfile::tempdir().unwrap();
        let evaluator_path = dirs.path().join("evaluator.key");
        let evaluator = Arc::new(
            nuclei::task::spawn_blocking(move || {
                gents_store::identity::KeyIdentity::load_or_create(evaluator_path, None)
            })
            .await
            .unwrap(),
        );
        let evaluator_did = evaluator.did().to_owned();
        let capability = evaluator.client_signing_capability().unwrap();
        home.set_evaluator(evaluator, capability);
        crate::runner::embedded::executor::install::grant_trial_operations(&home, &evaluator_did)
            .await
            .unwrap();
        gents_store::identity::GrantSet::HouseholdOwner
            .grant(
                &ConfigAccess::local_as(home.node.clone(), identity::Did::new(home.did()).unwrap()),
                &identity::Did::new(&evaluator_did).unwrap(),
            )
            .await
            .unwrap();
        let access = home.client_access(&evaluator_did).unwrap();
        let launching = Self { home, access, dirs };
        launching
            .install(vec![
                (Collection::Node, json!({"node_did": launching.owner()})),
                (Collection::EvalDefinition, definition(launching.owner())),
                (
                    Collection::InferenceBackend,
                    backend(
                        launching.owner(),
                        "backend",
                        "OpenAiCompatible",
                        json!({"kind": "unauthenticated"}),
                    ),
                ),
                (
                    Collection::InferenceSampling,
                    json!({"node_did": launching.owner(), "sampling_id": "sampling", "temperature": 0.0}),
                ),
                (
                    Collection::InferenceProfile,
                    profile(launching.owner(), "local", "backend", Some("sampling")),
                ),
            ])
            .await;
        launching
    }

    pub(crate) async fn install(&self, documents: Vec<(Collection, Value)>) {
        self.install_as(&self.access, documents).await;
    }

    pub(crate) async fn install_as(
        &self,
        access: &ConfigAccess,
        documents: Vec<(Collection, Value)>,
    ) {
        let plan = DesiredStateApplyPlan::new(
            documents
                .into_iter()
                .map(|(collection, value)| DesiredStateApplyDocument {
                    collection,
                    add: value.clone(),
                    update: value,
                })
                .collect(),
        )
        .unwrap();
        access
            .transact_write("freeze.test_fixture", |txn| {
                let plan = &plan;
                Box::pin(async move {
                    apply_desired_state_plan(
                        txn,
                        plan,
                        &gents_inference::resolved::ProviderProfilePolicy,
                    )
                    .await
                    .map(|_| ())
                })
            })
            .await
            .unwrap();
    }

    pub(crate) async fn delete(&self, collection: Collection, id: &str) {
        self.access
            .transact_write("freeze.test_delete", |txn| {
                Box::pin(async move {
                    let (doc_id, _) =
                        read_desired_state_record_in_txn(txn, collection, self.owner(), id)
                            .await?
                            .context("document to delete")?;
                    gents_store::test_support::delete_configuration_document(
                        txn,
                        collection.graphql_type(),
                        &doc_id,
                    )
                    .await
                    .map_err(anyhow::Error::from)
                })
            })
            .await
            .unwrap();
    }

    pub(crate) async fn grant_node_permissions(
        &self,
        actor: &str,
        permissions: &[gents_store::config_client::NodePermission],
    ) -> anyhow::Result<()> {
        let admin =
            ConfigAccess::local_as(self.home.node.clone(), identity::Did::new(self.owner())?);
        let actor = identity::Did::new(actor)?;
        for permission in permissions {
            admin.grant_node_permission(&actor, *permission).await?;
        }
        Ok(())
    }

    pub(crate) fn owner(&self) -> &str {
        self.home.did()
    }

    pub(crate) fn runs_dir(&self) -> PathBuf {
        self.dirs.path().join("eval/runs")
    }

    pub(crate) fn evaluator_did(&self) -> String {
        self.access.actor_did().unwrap()
    }

    pub(crate) fn provision_agent(&self) -> gents_protocol::agent_identity::AgentIdentityBinding {
        gents_store::identity::provision_agent_identity(self.home.node_identity.as_ref()).unwrap()
    }

    pub(crate) fn pack(&self, name: &str, bash_mode: &str) -> PathBuf {
        let root = self.dirs.path().join(name);
        write_fixture_pack(&root, bash_mode);
        root
    }

    fn request(&self, run_id: &str, pack: &Path) -> RunRequest {
        RunRequest {
            run_id: run_id.into(),
            owner: self.owner().into(),
            evaluator_did: self.evaluator_did(),
            definition_id: "monitor-findings".into(),
            split: EvalSplit::Validation,
            case_ids: None,
            cells: vec![CellRequest {
                cell_id: "baseline".into(),
                label: "baseline".into(),
                source: CellSource::Directory(pack.to_path_buf()),
                agent_slot: "monitor".into(),
                inference_profile_id: "local".into(),
            }],
            trials_per_case: 2,
            seed_base: 1000,
            deadline_secs: Some(600),
            concurrency: 1,
            max_infra_retries: 1,
            breaker_threshold: 5,
            purpose: "eval".into(),
            source_commit: "0deb7659c".into(),
            source_dirty: false,
            runs_dir: self.runs_dir(),
            divergences: None,
            captures: Vec::new(),
        }
    }
}

#[nuclei::test]
async fn launching_fixture_commits_user_signed_node_and_denies_ungranted_client() {
    let launching = Launching::new().await;
    let response = launching
        .access
        .execute("{ Node { _docID _version { cid } } }")
        .await
        .unwrap();
    let rows = response["data"]["Node"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    let cid = rows[0]["_version"][0]["cid"].as_str().unwrap();
    let evaluator = launching.evaluator_did();
    let (block, signature) = launching
        .home
        .node
        .authorized_signed_block_bytes_by(cid, &evaluator)
        .await
        .unwrap();
    let block = defra_core::block::Block::from_dag_cbor(&block).unwrap();
    let signature = defra_core::block::Signature::from_dag_cbor(&signature).unwrap();
    assert_eq!(
        db::block::verify::verified_signature_signer_did(&block, &signature).unwrap(),
        evaluator
    );
    assert_ne!(launching.owner(), evaluator);

    let stranger_path = launching.dirs.path().join("ungranted.key");
    let stranger = nuclei::task::spawn_blocking(move || {
        gents_store::identity::KeyIdentity::load_or_create(stranger_path, None)
    })
    .await
    .unwrap();
    let outsider = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            launching.home.graphql_endpoint(),
            stranger.did(),
        )
        .with_client_signing_capability(stranger.client_signing_capability().unwrap())
        .unwrap()
        .with_client_signed_agent_creates(),
    );
    let stranger_did = stranger.did().to_owned();
    let result = outsider
        .transact_write("freeze.ungranted", |txn| {
            let stranger_did = &stranger_did;
            Box::pin(async move {
                let node = json!({"node_did": stranger_did});
                let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                    collection: Collection::Node,
                    add: node.clone(),
                    update: node,
                }])?;
                apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await;
    assert!(result.is_err(), "ungranted user must not publish a Node");
}

fn definition(owner: &str) -> Value {
    json!({
        "definition_id": "monitor-findings",
        "node_did": owner,
        "comparability_version": 1,
        "subject": {"kind": "agent", "inference_slots": ["primary"]},
        "cases": [
            case("disk-warning", "validation"),
            case("train-case", "train"),
        ],
    })
}

#[test]
fn frozen_files_preserve_complete_snapshots_for_existing_readers() {
    let dir = tempfile::tempdir().unwrap();
    let before = RunSidecar {
        breaker_threshold: 5,
        captures: Vec::new(),
    };
    let runtime =
        gents_store::identity::KeyIdentity::load_or_create(dir.path().join("runtime.key"), None)
            .unwrap();
    let original: EvalDefinition = serde_json::from_value(definition(runtime.did())).unwrap();
    write_sidecar(dir.path(), &before).unwrap();
    write_frozen_definition(dir.path(), &original).unwrap();
    let sidecar_reader = std::fs::File::open(sidecar_path(dir.path())).unwrap();
    let definition_reader = std::fs::File::open(dir.path().join(DEFINITION_FILE)).unwrap();

    let after = RunSidecar {
        breaker_threshold: 10,
        ..before.clone()
    };
    let mut revised = original.clone();
    revised.comparability_version += 1;
    write_sidecar(dir.path(), &after).unwrap();
    write_frozen_definition(dir.path(), &revised).unwrap();

    assert_eq!(
        serde_json::from_reader::<_, RunSidecar>(sidecar_reader).unwrap(),
        before
    );
    assert_eq!(
        serde_json::from_reader::<_, EvalDefinition>(definition_reader).unwrap(),
        original
    );
    assert_eq!(read_sidecar(dir.path()).unwrap(), Some(after));
    assert_eq!(
        read_frozen_definition(dir.path(), &definition_ref(&revised).unwrap()).unwrap(),
        Some(revised)
    );
}

#[test]
fn seed_schema_is_covered_by_the_frozen_definition_digest() {
    let dir = tempfile::tempdir().unwrap();
    let mut value = definition("did:key:owner");
    value["cases"][0]["fixtures"] = json!({"seed_schemas": ["type Seed { message: String }"]});
    let original: EvalDefinition = serde_json::from_value(value).unwrap();
    let reference = definition_ref(&original).unwrap();
    write_frozen_definition(dir.path(), &original).unwrap();
    assert_eq!(
        read_frozen_definition(dir.path(), &reference).unwrap(),
        Some(original.clone())
    );
    let mut altered = original;
    altered.cases[0].fixtures.as_mut().unwrap().seed_schemas[0] =
        "type Seed { message: Int }".into();
    write_frozen_definition(dir.path(), &altered).unwrap();
    assert!(read_frozen_definition(dir.path(), &reference).is_err());
}

fn case(case_id: &str, split: &str) -> Value {
    json!({
        "case_id": case_id,
        "split": split,
        "stages": [{
            "stage_id": "check",
            "prompt": "Run the monitor.",
            "deadline_secs": 600,
            "checks": [{"check": "captured_rows_count", "params": {"name": "findings"}, "tier": "acceptance"}],
        }],
    })
}

fn backend(owner: &str, backend_id: &str, provider_kind: &str, auth: Value) -> Value {
    json!({
        "node_did": owner,
        "backend_id": backend_id,
        "name": "Workstation",
        "provider_kind": provider_kind,
        "endpoint": "http://127.0.0.1:8000/v1",
        "auth": auth,
    })
}

fn profile(owner: &str, profile_id: &str, backend_id: &str, sampling_id: Option<&str>) -> Value {
    json!({
        "node_did": owner,
        "profile_id": profile_id,
        "backend_id": backend_id,
        "model_name": "test-model",
        "sampling_id": sampling_id,
    })
}

pub(crate) const FIXTURE_PROMPT: &str = "Watch the mailbox.\n";

pub(crate) fn write_fixture_pack(root: &Path, bash_mode: &str) {
    std::fs::create_dir_all(root.join("agents/monitor")).unwrap();
    std::fs::write(root.join("README.md"), "# monitor fixture\n").unwrap();
    std::fs::write(root.join("agents/monitor/system_prompt.md"), FIXTURE_PROMPT).unwrap();
    let manifest = json!({
        "manifest_version": 1,
        "name": "monitor_fixture",
        "version": "1.0.0",
        "description": "Freeze fixture: one monitor behavior.",
        "authors": ["gents-ai contributors"],
        "assets": [
            "README.md",
            "agents/monitor/system_prompt.md",
            "pack_config.json",
        ],
        "config": "pack_config.json",
        "inference_slots": [{
            "name": "primary",
            "description": "Runs the monitor behavior.",
            "agents": ["monitor"],
        }],
    });
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec_pretty(&manifest).unwrap(),
    )
    .unwrap();
    let config = json!({
        "agents": [{
            "agent_slot": "monitor",
            "display_name": "Monitor",
            "context_id": "monitor-context",
            "inference_profile_id": "gents:inference-slot:primary",
        }],
        "contexts": [{
            "context_id": "monitor-context",
            "display_name": "Monitor",
            "system_prompt": "./agents/monitor/system_prompt.md",
            "tools_id": "monitor-tools",
        }],
        "tools": [{
            "tools_id": "monitor-tools",
            "display_name": "Monitor tools",
            "host": {"bash": {"mode": bash_mode}},
        }],
    });
    std::fs::write(
        root.join("pack_config.json"),
        serde_json::to_vec_pretty(&config).unwrap(),
    )
    .unwrap();
}

/// A pack whose `subject` agent's Tools select a plugin the pack ships,
/// with limits only a consenting install grants. Returns the artifact.
pub(crate) fn write_plugin_pack(root: &Path) -> Vec<u8> {
    write_plugin_pack_with(root, |_| {})
}

/// [`write_plugin_pack`] with `edit` applied to its manifest.
pub(crate) fn write_plugin_pack_with(root: &Path, edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    use gents_pack::plugin::test_fixtures::{build_plugin_afb, constant_output_wat};

    std::fs::create_dir_all(root.join("plugins")).unwrap();
    std::fs::write(root.join("README.md"), "# plugin fixture\n").unwrap();
    let afb = build_plugin_afb(&constant_output_wat(br#"{"native_echo":"ok"}"#));
    std::fs::write(root.join("plugins/native_echo.afb"), &afb).unwrap();
    let mut manifest = json!({
            "manifest_version": 1,
            "name": "plugin_fixture",
            "namespace": "fixture",
            "version": "1.0.0",
            "description": "A pack whose agent is given a plugin the pack ships.",
            "authors": ["gents-ai contributors"],
            "assets": ["README.md", "pack_config.json", "plugins/native_echo.afb"],
            "config": "pack_config.json",
            "inference_slots": [{
                "name": "primary",
                "description": "Runs the subject agent.",
                "agents": ["subject"],
            }],
            "plugins": [{
                "name": "native_echo",
                "description": "Returns a constant.",
                "artifact": "plugins/native_echo.afb",
                "language": "rust",
                "input_schema": {"type": "object", "properties": {}, "additionalProperties": false},
                "limits": {"memory_mib": 64, "wall_clock_secs": 30},
            }],
    });
    edit(&mut manifest);
    std::fs::write(
        root.join("manifest.json"),
        serde_json::to_vec(&manifest).unwrap(),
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
            }],
            "contexts": [{
                "context_id": "subject-context",
                "display_name": "Subject",
                "tools_id": "subject-tools",
            }],
            "tools": [{
                "tools_id": "subject-tools",
                "display_name": "Subject tools",
                "integrations": {"plugins": [{"plugin": "fixture/native_echo"}]},
            }],
        }))
        .unwrap(),
    )
    .unwrap();
    afb
}

fn refusal(error: &anyhow::Error) -> String {
    freeze_refused(error)
        .unwrap_or_else(|| panic!("expected a FreezeRefused, got {error:#}"))
        .0
        .clone()
}

fn sidecar(run_dir: &Path) -> Value {
    serde_json::from_slice(&std::fs::read(run_dir.join("run.json")).unwrap()).unwrap()
}

#[nuclei::test]
async fn freeze_writes_the_run_materializes_the_pack_and_is_idempotent() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let request = launching.request("run-1", &pack);

    let frozen = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    assert_eq!(frozen.record.origin.case_ids, ["disk-warning"]);
    assert_eq!(
        frozen.record.origin.denominator_policy,
        DENOMINATOR_POLICY_V1
    );
    assert_eq!(frozen.record.origin.taxonomy_version, TAXONOMY_VERSION);
    assert_eq!(
        frozen.record.origin.check_registry_version,
        CHECK_REGISTRY_VERSION
    );
    assert_eq!(frozen.definition.definition_id, "monitor-findings");

    let cell = &frozen.cells[0];
    assert_eq!(cell.spec.subject.agent_slot, "monitor");
    assert!(cell.spec.subject.pack_digest.starts_with("sha256:"));
    assert_eq!(
        frozen.record.origin.cells[0].subject.pack_digest,
        cell.spec.subject.pack_digest
    );
    assert!(!cell.tools_unrestricted_bash);
    assert_eq!(cell.inference.profile["profile_id"], "local");
    assert_eq!(cell.inference.backend["backend_id"], "backend");
    assert_eq!(
        cell.inference.sampling.as_ref().expect("sampling document")["sampling_id"],
        "sampling"
    );
    assert_eq!(cell.inference.seed, 0, "the loop seeds each trial");

    assert!(cell.pack_dir.join("manifest.json").exists());
    assert!(cell
        .pack_dir
        .join("agents/monitor/system_prompt.md")
        .exists());
    assert_eq!(sidecar(&frozen.run_dir)["breaker_threshold"], 5);

    let again = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    assert_eq!(again.record, frozen.record, "a frozen run is reused whole");
}

#[nuclei::test]
async fn freeze_records_the_requested_evaluator_and_refuses_an_empty_one() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let request = launching.request("run-1", &pack);

    let frozen = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    assert_eq!(frozen.record.evaluator_did, request.evaluator_did);
    assert_ne!(
        frozen.record.evaluator_did, frozen.record.owner,
        "the launching home is not the owning principal in this fixture"
    );
    let stored = load_run(&launching.access, launching.owner(), "run-1")
        .await
        .unwrap()
        .expect("the frozen run");
    assert_eq!(stored.evaluator_did, request.evaluator_did);

    for empty in ["", "   "] {
        let mut anonymous = launching.request("run-2", &pack);
        anonymous.evaluator_did = empty.into();
        let error = freeze(&launching.access, &anonymous, Isolation::Embedded)
            .await
            .unwrap_err();
        assert!(refusal(&error).contains("evaluator DID"), "{error:#}");
    }
}

#[nuclei::test]
async fn freeze_refuses_a_duplicate_or_unsafe_cell_id() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");

    let mut duplicate = launching.request("run-1", &pack);
    duplicate.cells.push(duplicate.cells[0].clone());
    let error = freeze(&launching.access, &duplicate, Isolation::Embedded)
        .await
        .unwrap_err();
    let reason = refusal(&error);
    assert!(
        reason.contains("baseline") && reason.contains("twice"),
        "{reason}"
    );

    let mut empty = launching.request("run-1", &pack);
    empty.cells.clear();
    let error = freeze(&launching.access, &empty, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("no cell"), "{error:#}");

    for escaping in ["..", "../sibling", "nested/cell", ""] {
        let mut unsafe_id = launching.request("run-1", &pack);
        unsafe_id.cells[0].cell_id = escaping.into();
        let error = freeze(&launching.access, &unsafe_id, Isolation::Embedded)
            .await
            .unwrap_err();
        let reason = refusal(&error);
        assert!(
            reason.contains("cell_id") && reason.contains("path component"),
            "{escaping:?}: {reason}"
        );
    }

    let mut unsafe_run = launching.request("../escape", &pack);
    unsafe_run.cells[0].cell_id = "baseline".into();
    let error = freeze(&launching.access, &unsafe_run, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("run_id"), "{error:#}");
}

#[nuclei::test]
async fn freeze_materializes_only_the_declared_assets() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    std::fs::write(pack.join("scratch.txt"), "not declared\n").unwrap();
    std::fs::create_dir_all(pack.join(".git")).unwrap();
    std::fs::write(pack.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();

    let frozen = freeze(
        &launching.access,
        &launching.request("run-1", &pack),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    let materialized = &frozen.cells[0].pack_dir;
    assert!(materialized.join("manifest.json").exists());
    assert!(materialized
        .join("agents/monitor/system_prompt.md")
        .exists());
    assert!(!materialized.join("scratch.txt").exists());
    assert!(!materialized.join(".git").exists());
    assert!(
        !materialized.with_file_name("pack.tmp").exists(),
        "the staging directory is renamed into place, never left behind"
    );
}

#[nuclei::test]
async fn freeze_refuses_a_seed_range_past_i64() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");

    let mut overflowing = launching.request("run-1", &pack);
    overflowing.seed_base = i64::MAX;
    overflowing.trials_per_case = 2;
    let error = freeze(&launching.access, &overflowing, Isolation::Embedded)
        .await
        .unwrap_err();
    let reason = refusal(&error);
    assert!(
        reason.contains("seed_base") && reason.contains("trials_per_case"),
        "{reason}"
    );
    assert!(
        !launching.runs_dir().join("run-1").exists(),
        "a refused request writes nothing"
    );

    let mut fitting = launching.request("run-2", &pack);
    fitting.seed_base = i64::MAX;
    fitting.trials_per_case = 1;
    let frozen = freeze(&launching.access, &fitting, Isolation::Embedded)
        .await
        .unwrap();
    assert_eq!(frozen.record.origin.seed_base, i64::MAX);
}

#[nuclei::test]
async fn freeze_refuses_a_changed_origin_for_an_existing_run_id() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let request = launching.request("run-1", &pack);
    freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();

    let mut changed = request.clone();
    changed.trials_per_case = 3;
    let error = freeze(&launching.access, &changed, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("different origin"), "{error:#}");
}

#[nuclei::test]
async fn freeze_refuses_an_unknown_case_and_a_case_off_the_split() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");

    let mut unknown = launching.request("run-1", &pack);
    unknown.case_ids = Some(vec!["nope".into()]);
    let error = freeze(&launching.access, &unknown, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("nope"), "{error:#}");

    let mut off_split = launching.request("run-2", &pack);
    off_split.case_ids = Some(vec!["train-case".into()]);
    let error = freeze(&launching.access, &off_split, Isolation::Embedded)
        .await
        .unwrap_err();
    let reason = refusal(&error);
    assert!(
        reason.contains("train-case") && reason.contains("split"),
        "{reason}"
    );
}

#[nuclei::test]
async fn freeze_refuses_any_host_bash_under_embedded_but_not_under_process() {
    let launching = Launching::new().await;

    for (run_id, mode) in [("embedded-ro", "ReadOnly"), ("embedded-rw", "Unrestricted")] {
        let pack = launching.pack(&format!("bash-{mode}"), mode);
        let error = freeze(
            &launching.access,
            &launching.request(run_id, &pack),
            Isolation::Embedded,
        )
        .await
        .unwrap_err();
        let reason = refusal(&error);
        assert!(
            reason.contains("monitor-tools") && reason.contains(mode),
            "{mode}: {reason}"
        );
        assert!(
            !launching.runs_dir().join(run_id).exists(),
            "a refused request leaves no run directory behind: {run_id}"
        );
    }

    let off = launching.pack("pack", "Off");
    let frozen = freeze(
        &launching.access,
        &launching.request("embedded-off", &off),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    assert!(!frozen.cells[0].tools_unrestricted_bash);

    let unrestricted = launching.pack("bash-Unrestricted", "Unrestricted");
    let frozen = freeze(
        &launching.access,
        &launching.request("process", &unrestricted),
        Isolation::Process,
    )
    .await
    .unwrap();
    assert!(frozen.cells[0].tools_unrestricted_bash);

    let read_only = launching.pack("bash-ReadOnly", "ReadOnly");
    let frozen = freeze(
        &launching.access,
        &launching.request("process-read-only", &read_only),
        Isolation::Process,
    )
    .await
    .unwrap();
    assert!(
        !frozen.cells[0].tools_unrestricted_bash,
        "read-only bash is host bash, but it is not unrestricted bash"
    );
}

#[nuclei::test]
async fn freeze_refuses_a_plugin_artifact_that_is_missing_or_not_admitted() {
    let launching = Launching::new().await;
    let request = |run_id: &str, pack: &Path| {
        let mut request = launching.request(run_id, pack);
        request.cells[0].agent_slot = "subject".into();
        request
    };

    let missing = launching.dirs.path().join("missing");
    write_plugin_pack(&missing);
    std::fs::remove_file(missing.join("plugins/native_echo.afb")).unwrap();
    let corrupt = launching.dirs.path().join("corrupt");
    write_plugin_pack(&corrupt);
    std::fs::write(corrupt.join("plugins/native_echo.afb"), b"not an artifact").unwrap();
    for (run_id, pack, next) in [
        ("missing", &missing, "does not hold"),
        ("corrupt", &corrupt, "is not a plugin this runtime admits"),
    ] {
        let error = freeze(
            &launching.access,
            &request(run_id, pack),
            Isolation::Embedded,
        )
        .await
        .unwrap_err();
        let reason = refusal(&error);
        assert!(
            reason.contains("fixture/native_echo")
                && reason.contains("plugins/native_echo.afb")
                && reason.contains(next)
                && reason.contains("gents config pack build"),
            "{run_id}: {reason}"
        );
        assert!(
            !launching.runs_dir().join(run_id).exists(),
            "a refused request leaves no run directory behind: {run_id}"
        );
    }

    let built = launching.dirs.path().join("built");
    let afb = write_plugin_pack(&built);
    let frozen = freeze(
        &launching.access,
        &request("built", &built),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    assert_eq!(
        std::fs::read(frozen.cells[0].pack_dir.join("plugins/native_echo.afb")).unwrap(),
        afb
    );
}

/// [`write_plugin_pack`] whose plugin also declares `grant`.
pub(crate) fn write_granted_plugin_pack(root: &Path, grant: Value) -> Vec<u8> {
    write_plugin_pack_with(root, |manifest| {
        let plugin = manifest["plugins"][0].as_object_mut().unwrap();
        plugin.extend(grant.as_object().unwrap().clone());
    })
}

pub(crate) fn plugin_manifold(grant: Value) -> Value {
    let mut manifold = json!({
        "fs": "None", "net": "None", "env": "None", "crypto": false, "child_process": false,
    });
    manifold
        .as_object_mut()
        .unwrap()
        .extend(grant.as_object().unwrap().clone());
    json!({ "manifold": manifold })
}

#[nuclei::test]
async fn an_embedded_subjects_plugins_hold_only_their_sandbox_and_limits() {
    let launching = Launching::new().await;
    let request = |run_id: &str, pack: &Path| {
        let mut request = launching.request(run_id, pack);
        request.cells[0].agent_slot = "subject".into();
        request
    };

    let sealed = launching.dirs.path().join("sealed");
    write_plugin_pack(&sealed);
    freeze(
        &launching.access,
        &request("sealed", &sealed),
        Isolation::Embedded,
    )
    .await
    .expect("a sealed plugin with bounded limits is admitted");

    let network = plugin_manifold(json!({"net": {"OutboundHttp": ["https://example.invalid"]}}));
    let mut service = plugin_manifold(json!({"child_process": true}));
    service["service"] = json!({"argv": ["plugins/native_echo"], "startup_timeout_secs": 5});
    for (run_id, grant, reach) in [
        (
            "network",
            network.clone(),
            "HTTP to https://example.invalid",
        ),
        (
            "files",
            plugin_manifold(json!({"fs": {"ReadOnly": ["/workspace"]}})),
            "read /workspace",
        ),
        (
            "environment",
            plugin_manifold(json!({"env": {"AllowList": ["HOME"]}})),
            "environment HOME",
        ),
        ("service", service, "native service"),
    ] {
        let pack = launching.dirs.path().join(run_id);
        write_granted_plugin_pack(&pack, grant);
        let error = freeze(
            &launching.access,
            &request(run_id, &pack),
            Isolation::Embedded,
        )
        .await
        .unwrap_err();
        let reason = refusal(&error);
        assert!(
            reason.contains("fixture/native_echo")
                && reason.contains(reach)
                && reason.contains("an embedded trial shares this host")
                && reason.contains("--allow-host-bash"),
            "{run_id}: {reason}"
        );
        assert!(
            !launching.runs_dir().join(run_id).exists(),
            "a refused request leaves no run directory behind: {run_id}"
        );
    }

    let contained = launching.dirs.path().join("contained");
    write_granted_plugin_pack(&contained, network);
    freeze(
        &launching.access,
        &request("contained", &contained),
        Isolation::Contained,
    )
    .await
    .expect("a contained run grants what the plugin declares");
    let error = thaw(
        &launching.access,
        launching.owner(),
        "contained",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    assert!(
        refusal(&error).contains("an embedded trial shares this host"),
        "a contained run resumes only contained: {error:#}"
    );
    thaw(
        &launching.access,
        launching.owner(),
        "contained",
        &launching.runs_dir(),
        Isolation::Contained,
    )
    .await
    .unwrap();
}

#[nuclei::test]
async fn host_bash_holds_only_when_the_subject_and_the_launcher_both_ask_for_it() {
    let launching = Launching::new().await;
    let mut opted_in = definition(launching.owner());
    opted_in["definition_id"] = json!("monitor-findings-bash");
    opted_in["subject"]["host_bash"] = json!(true);
    launching
        .install(vec![(Collection::EvalDefinition, opted_in)])
        .await;
    let request = |run_id: &str, pack: &Path, host_bash: bool| {
        let mut request = launching.request(run_id, pack);
        if host_bash {
            request.definition_id = "monitor-findings-bash".into();
        }
        request
    };
    let unrestricted = launching.pack("bash-Unrestricted", "Unrestricted");

    let error = freeze(
        &launching.access,
        &request("no-switch", &unrestricted, true),
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    let reason = refusal(&error);
    assert!(
        reason.contains("--allow-host-bash")
            && reason.contains("GENTS_EVAL_ALLOW_HOST_BASH")
            && reason.contains("container"),
        "{reason}"
    );
    assert!(!launching.runs_dir().join("no-switch").exists());

    let error = freeze(
        &launching.access,
        &request("no-opt-in", &unrestricted, false),
        Isolation::Contained,
    )
    .await
    .unwrap_err();
    let reason = refusal(&error);
    assert!(
        reason.contains("monitor-tools") && reason.contains("host_bash"),
        "{reason}"
    );
    assert!(!launching.runs_dir().join("no-opt-in").exists());

    let off = launching.pack("pack", "Off");
    let frozen = freeze(
        &launching.access,
        &request("switch-alone", &off, false),
        Isolation::Contained,
    )
    .await
    .unwrap();
    assert!(!frozen.cells[0].tools_unrestricted_bash);

    let read_only = launching.pack("bash-ReadOnly", "ReadOnly");
    freeze(
        &launching.access,
        &request("both-read-only", &read_only, true),
        Isolation::Contained,
    )
    .await
    .unwrap();

    let frozen = freeze(
        &launching.access,
        &request("both", &unrestricted, true),
        Isolation::Contained,
    )
    .await
    .unwrap();
    assert!(frozen.cells[0].tools_unrestricted_bash);
    assert!(frozen.definition.subject.host_bash);

    let error = thaw(
        &launching.access,
        launching.owner(),
        "both",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    assert!(
        refusal(&error).contains("--allow-host-bash"),
        "a contained run resumes only contained: {error:#}"
    );
    let thawed = thaw(
        &launching.access,
        launching.owner(),
        "both",
        &launching.runs_dir(),
        Isolation::Contained,
    )
    .await
    .unwrap();
    assert!(thawed.cells[0].tools_unrestricted_bash);
}

#[test]
fn embedded_host_bash_admission_matches_lean_model() {
    use gents_lean_vocab::families::eval_embedded_host_bash_admitted as fam;
    fam::replay(|input: &fam::Input| {
        pack::embedded_host_bash_admitted(
            input.subject_opts_in,
            input.sandbox_enforced,
            input.workspace_write_grant,
        )
    });
}

#[nuclei::test]
async fn freeze_refuses_an_oauth_backend() {
    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::InferenceBackend,
                backend(
                    launching.owner(),
                    "subscription",
                    "ClaudeCliSubscription",
                    json!({"kind": "node_oauth"}),
                ),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "borrowed", "subscription", None),
            ),
        ])
        .await;
    let pack = launching.pack("pack", "Off");
    let mut request = launching.request("run-1", &pack);
    request.cells[0].inference_profile_id = "borrowed".into();

    let error = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("node_oauth"), "{error:#}");
}

#[nuclei::test]
async fn freeze_refuses_a_profile_whose_sampling_document_is_missing() {
    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::InferenceSampling,
                json!({"node_did": launching.owner(), "sampling_id": "spare", "temperature": 1.0}),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "dangling", "backend", Some("spare")),
            ),
        ])
        .await;
    launching
        .delete(Collection::InferenceSampling, "spare")
        .await;
    let pack = launching.pack("pack", "Off");
    let mut request = launching.request("run-1", &pack);
    request.cells[0].inference_profile_id = "dangling".into();

    let error = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("spare"), "{error:#}");
}

#[nuclei::test]
async fn freeze_refuses_an_invalidated_run() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let request = launching.request("run-1", &pack);
    let origin = RunOrigin {
        definition: crate::DefinitionRef {
            definition_id: "monitor-findings".into(),
            comparability_version: 1,
            digest: "sha256:whatever".into(),
        },
        split: EvalSplit::Validation,
        case_ids: vec!["disk-warning".into()],
        cells: Vec::new(),
        trials_per_case: 2,
        seed_base: 1000,
        deadline_secs: Some(600),
        concurrency: 1,
        denominator_policy: DENOMINATOR_POLICY_V1.into(),
        taxonomy_version: TAXONOMY_VERSION.into(),
        max_infra_retries: 1,
        check_registry_version: CHECK_REGISTRY_VERSION.into(),
        source_commit: "0deb7659c".into(),
        source_dirty: false,
        purpose: "eval".into(),
        breaker_threshold: 5,
    };
    create_run(
        &launching.access,
        "run-1",
        launching.owner(),
        &launching.evaluator_did(),
        &origin,
    )
    .await
    .unwrap();
    invalidate_run(
        &launching.access,
        launching.owner(),
        "run-1",
        &launching.evaluator_did(),
        "grader bug",
    )
    .await
    .unwrap();

    let error = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("invalidated"), "{error:#}");
}

#[nuclei::test]
async fn freeze_refuses_a_malformed_purpose() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    for malformed in ["optimization:", "other"] {
        let mut request = launching.request("run-1", &pack);
        request.purpose = malformed.into();
        let error = freeze(&launching.access, &request, Isolation::Embedded)
            .await
            .unwrap_err();
        assert!(refusal(&error).contains(malformed), "{error:#}");
    }
    for (run_id, purpose) in [
        ("plain", "eval"),
        ("tuned", "optimization:job-1"),
        ("draft", PILOT_PURPOSE),
    ] {
        let mut request = launching.request(run_id, &pack);
        request.purpose = purpose.into();
        let frozen = freeze(&launching.access, &request, Isolation::Embedded)
            .await
            .unwrap();
        assert_eq!(frozen.record.origin.purpose, purpose);
    }
}

#[nuclei::test]
async fn freeze_persists_request_captures_and_refuses_a_changed_list() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let mut request = launching.request("run-1", &pack);
    request.captures = vec![Capture::Documents {
        name: "findings".into(),
        collection: "ExperimentFinding".into(),
        filter: json!({}),
        fields: vec!["finding_id".into()],
        signer: false,
        signed_by: None,
        node: None,
    }];

    let frozen = freeze(&launching.access, &request, Isolation::Embedded)
        .await
        .unwrap();
    assert_eq!(frozen.captures, request.captures);
    assert_eq!(
        sidecar(&frozen.run_dir)["captures"][0]["name"],
        "findings",
        "the capture list is frozen next to the run"
    );

    let mut changed = request.clone();
    changed.captures.clear();
    let error = freeze(&launching.access, &changed, Isolation::Embedded)
        .await
        .unwrap_err();
    assert!(refusal(&error).contains("capture"), "{error:#}");
}

#[nuclei::test]
async fn freeze_writes_the_definition_it_froze_and_resume_reads_it_back() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let frozen = freeze(
        &launching.access,
        &launching.request("run-def", &pack),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    let path = frozen.run_dir.join(DEFINITION_FILE);
    assert!(path.is_file());
    let read = read_frozen_definition(&frozen.run_dir, &frozen.record.origin.definition)
        .unwrap()
        .expect("the file is there");
    assert_eq!(read, frozen.definition);

    let mut edited = serde_json::to_value(&frozen.definition).unwrap();
    edited["title"] = json!("edited after the freeze");
    launching
        .install(vec![(Collection::EvalDefinition, edited)])
        .await;
    let thawed = thaw(
        &launching.access,
        launching.owner(),
        "run-def",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    assert_eq!(thawed.definition, frozen.definition);

    let mut tampered = serde_json::to_value(&frozen.definition).unwrap();
    tampered["comparability_version"] = json!(99);
    std::fs::write(&path, serde_json::to_vec(&tampered).unwrap()).unwrap();
    let error =
        read_frozen_definition(&frozen.run_dir, &frozen.record.origin.definition).unwrap_err();
    assert!(refusal(&error).contains("no longer digests"), "{error:#}");
    let error = thaw(
        &launching.access,
        launching.owner(),
        "run-def",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    assert!(refusal(&error).contains("no longer digests"), "{error:#}");
}

#[nuclei::test]
async fn a_run_frozen_without_the_file_falls_back_to_the_live_definition() {
    let launching = Launching::new().await;
    let pack = launching.pack("pack", "Off");
    let frozen = freeze(
        &launching.access,
        &launching.request("run-old", &pack),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    std::fs::remove_file(frozen.run_dir.join(DEFINITION_FILE)).unwrap();
    assert_eq!(
        read_frozen_definition(&frozen.run_dir, &frozen.record.origin.definition).unwrap(),
        None
    );
    let thawed = thaw(
        &launching.access,
        launching.owner(),
        "run-old",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap();
    assert_eq!(thawed.definition, frozen.definition);
}

#[test]
fn a_definitions_core_packs_must_be_core_packs_the_build_carries() {
    use super::validate::validate_core_packs;
    let mut definition: EvalDefinition = serde_json::from_value(json!({
        "definition_id": "core-packs",
        "node_did": "did:key:owner",
        "comparability_version": 1,
        "subject": {"kind": "agent", "core_packs": ["gents/script"]},
        "cases": [{"case_id": "c", "split": "train", "stages": [{"stage_id": "s", "prompt": "p",
            "checks": [{"check": "tool_calls_expected", "params": {"required": ["script"]}, "tier": "acceptance"}]}]}]
    }))
    .unwrap();
    let carried: &[(&str, &[u8])] = &[("gents/script", b"archive")];
    validate_core_packs(&definition, carried).unwrap();
    let missing = refusal(&validate_core_packs(&definition, &[]).unwrap_err());
    assert!(
        missing.contains("gents/script") && missing.contains("make core-packs"),
        "{missing}"
    );
    definition.subject.core_packs = vec!["gents/nonesuch".into()];
    let unknown = refusal(&validate_core_packs(&definition, carried).unwrap_err());
    assert!(unknown.contains("is not a core pack"), "{unknown}");
}

#[test]
fn a_definitions_core_packs_need_a_subject_that_can_install_them() {
    use super::pack::load_pack;
    use super::validate::validate_core_pack_installer;
    let write = |root: &std::path::Path, self_config: Value| {
        std::fs::create_dir_all(root).unwrap();
        std::fs::write(root.join("README.md"), "# subject\n").unwrap();
        std::fs::write(
            root.join("manifest.json"),
            serde_json::to_vec(&json!({
                "manifest_version": 1, "name": "subject", "version": "1.0.0",
                "description": "A subject.", "authors": ["tests"],
                "assets": ["README.md", "pack_config.json"], "config": "pack_config.json",
                "inference_slots": [{"name": "engineer", "description": "Runs the subject.",
                    "agents": ["engineer"]}],
            }))
            .unwrap(),
        )
        .unwrap();
        std::fs::write(
            root.join("pack_config.json"),
            serde_json::to_vec(&json!({
                "agents": [{"agent_slot": "engineer", "context_id": "context",
                    "inference_profile_id": "gents:inference-slot:engineer"}],
                "contexts": [{"context_id": "context", "system_prompt": "Work.", "tools_id": "tools"}],
                "tools": [{"tools_id": "tools", "self_config": self_config}],
            }))
            .unwrap(),
        )
        .unwrap();
    };
    let dir = tempfile::tempdir().unwrap();
    let (granted, ungranted) = (dir.path().join("granted"), dir.path().join("ungranted"));
    write(
        &granted,
        serde_json::to_value(gents_tools::builtin::self_config::engineer_self_config()).unwrap(),
    );
    write(&ungranted, json!({"enable_self_config": true}));
    let mut definition: EvalDefinition = serde_json::from_value(json!({
        "definition_id": "core-packs",
        "node_did": "did:key:owner",
        "comparability_version": 1,
        "subject": {"kind": "agent", "core_packs": ["gents/script"]},
        "cases": [{"case_id": "c", "split": "train", "stages": [{"stage_id": "s", "prompt": "p",
            "checks": [{"check": "tool_calls_expected", "params": {"required": ["script"]}, "tier": "acceptance"}]}]}]
    }))
    .unwrap();
    let load = |root: &std::path::Path| {
        load_pack(&CellSource::Directory(root.to_owned()), "did:key:owner").unwrap()
    };
    validate_core_pack_installer(&definition, "base", "engineer", &load(&granted).authored)
        .unwrap();
    let refused = refusal(
        &validate_core_pack_installer(&definition, "base", "engineer", &load(&ungranted).authored)
            .unwrap_err(),
    );
    assert!(
        refused.contains("enable_pack_install") && refused.contains("\"base\""),
        "{refused}"
    );
    definition.subject.core_packs.clear();
    validate_core_pack_installer(&definition, "base", "engineer", &load(&ungranted).authored)
        .unwrap();
}

#[test]
fn node_oauth_freeze_decision_matches_lean_model() {
    gents_lean_vocab::families::eval_node_oauth_freeze_decision::replay::<
        documents::NodeOauthFreezeDecision,
    >(|input| {
        documents::node_oauth_freeze_decision(
            input.uses_node_oauth,
            input.allow_node_oauth,
            input.has_oauth_provider,
            input.allows_host_bash,
            input.containerized,
            input.has_matching_credentials,
        )
    });
}

fn oauth_credential_fixture(
    node_did: &str,
    provider: &str,
    credential_id: &str,
    account_ref: Option<&str>,
    access_token: &str,
    refresh_token: &str,
    enabled: bool,
) -> gents_inference::auth::credential::OAuthCredential {
    gents_inference::auth::credential::OAuthCredential {
        doc_id: None,
        credential_id: credential_id.to_owned(),
        node_did: node_did.to_owned(),
        provider: provider.to_owned(),
        access_token: access_token.to_owned(),
        refresh_token: refresh_token.to_owned(),
        id_token: None,
        account_id: Some("acct-fixture-1".to_owned()),
        chatgpt_plan_type: None,
        is_fedramp: false,
        access_token_expires_at: chrono::Utc::now() + chrono::Duration::hours(1),
        last_refresh: None,
        enabled,
        account_ref: account_ref.map(str::to_owned),
        connected_at: Some(chrono::Utc::now()),
        provider_account_key: account_ref.map(|r| format!("key-{r}")),
        label: account_ref.map(|r| format!("Label {r}")),
    }
}

#[nuclei::test]
async fn freeze_allows_node_oauth_and_pool_only_when_opted_in_and_credentials_exist() {
    use gents_inference::auth::claude::CLAUDE_OAUTH_PROVIDER;
    use gents_inference::auth::credential::{upsert_oauth_credential_on, OAuthBrokerClient};
    use gents_inference::clients::chatgpt_codex::CHATGPT_CODEX_PROVIDER;

    const ACCESS_CLAUDE_A: &str = "sentinel-claude-access-a-9911";
    const REFRESH_CLAUDE_A: &str = "sentinel-claude-refresh-a-9911";
    const ACCESS_CLAUDE_B: &str = "sentinel-claude-access-b-9922";
    const REFRESH_CLAUDE_B: &str = "sentinel-claude-refresh-b-9922";
    const ACCESS_CODEX: &str = "sentinel-codex-access-9933";
    const REFRESH_CODEX: &str = "sentinel-codex-refresh-9933";

    let launching = Launching::new().await;
    launching
        .install(vec![
            (
                Collection::InferenceBackend,
                backend(
                    launching.owner(),
                    "claude-single",
                    "ClaudeCliSubscription",
                    json!({"kind": "node_oauth"}),
                ),
            ),
            (
                Collection::InferenceBackend,
                backend(
                    launching.owner(),
                    "claude-pinned",
                    "ClaudeCliSubscription",
                    json!({"kind": "node_oauth", "account_ref": "work"}),
                ),
            ),
            (
                Collection::InferenceBackend,
                backend(
                    launching.owner(),
                    "claude-pool",
                    "ClaudeCliSubscription",
                    json!({"kind": "node_oauth_pool", "allow_overage": false}),
                ),
            ),
            (
                Collection::InferenceBackend,
                backend(
                    launching.owner(),
                    "codex-single",
                    "ChatGptCodex",
                    json!({"kind": "node_oauth"}),
                ),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "p-claude", "claude-single", None),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "p-claude-work", "claude-pinned", None),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "p-claude-pool", "claude-pool", None),
            ),
            (
                Collection::InferenceProfile,
                profile(launching.owner(), "p-codex", "codex-single", None),
            ),
        ])
        .await;

    let pack = launching.pack("pack", "Off");

    for (run_id, profile_id) in [
        ("refuse-pool", "p-claude-pool"),
        ("refuse-codex", "p-codex"),
    ] {
        let mut request = launching.request(run_id, &pack);
        request.cells[0].inference_profile_id = profile_id.into();
        let error = freeze(&launching.access, &request, Isolation::Embedded)
            .await
            .unwrap_err();
        assert!(refusal(&error).contains("node_oauth"), "{error:#}");
        assert!(!launching.runs_dir().join(run_id).exists());
    }

    let disabled = oauth_credential_fixture(
        launching.owner(),
        CLAUDE_OAUTH_PROVIDER,
        &format!("{CLAUDE_OAUTH_PROVIDER}:disabled"),
        Some("work"),
        "disabled-access",
        "disabled-refresh",
        false,
    );
    upsert_oauth_credential_on(&launching.access, &disabled)
        .await
        .unwrap();
    for (run_id, profile_id) in [
        ("missing-claude", "p-claude"),
        ("missing-pinned", "p-claude-work"),
        ("missing-pool", "p-claude-pool"),
        ("missing-codex", "p-codex"),
    ] {
        let mut request = launching.request(run_id, &pack);
        request.cells[0].inference_profile_id = profile_id.into();
        let error = freeze_with_archives(
            &launching.access,
            &request,
            FreezeEnv {
                isolation: Isolation::Embedded,
                archives: gents_core_packs::archives(),
                allow_node_oauth: true,
                containerized: false,
            },
        )
        .await
        .unwrap_err();
        assert!(
            refusal(&error).contains("requires an enabled OAuthCredential"),
            "{profile_id}: {error:#}"
        );
        assert!(!launching.runs_dir().join(run_id).exists());
    }

    let claude_a = oauth_credential_fixture(
        launching.owner(),
        CLAUDE_OAUTH_PROVIDER,
        &format!("{CLAUDE_OAUTH_PROVIDER}:work"),
        Some("work"),
        ACCESS_CLAUDE_A,
        REFRESH_CLAUDE_A,
        true,
    );
    let claude_b = oauth_credential_fixture(
        launching.owner(),
        CLAUDE_OAUTH_PROVIDER,
        &format!("{CLAUDE_OAUTH_PROVIDER}:personal"),
        Some("personal"),
        ACCESS_CLAUDE_B,
        REFRESH_CLAUDE_B,
        true,
    );
    let codex = oauth_credential_fixture(
        launching.owner(),
        CHATGPT_CODEX_PROVIDER,
        &format!("{CHATGPT_CODEX_PROVIDER}:{}", launching.owner()),
        None,
        ACCESS_CODEX,
        REFRESH_CODEX,
        true,
    );
    for cred in [&claude_a, &claude_b, &codex] {
        upsert_oauth_credential_on(&launching.access, cred)
            .await
            .unwrap();
    }

    let bash_pack = launching.pack("pack-bash", "Unrestricted");
    let mut bash_oauth_req = launching.request("refuse-oauth-host-bash", &bash_pack);
    bash_oauth_req.cells[0].inference_profile_id = "p-codex".into();
    let bash_error = freeze_with_archives(
        &launching.access,
        &bash_oauth_req,
        FreezeEnv {
            isolation: Isolation::Process,
            archives: gents_core_packs::archives(),
            allow_node_oauth: true,
            containerized: false,
        },
    )
    .await
    .unwrap_err();
    assert!(refusal(&bash_error).contains("host bash"), "{bash_error:#}");
    assert!(!launching.runs_dir().join("refuse-oauth-host-bash").exists());

    let mut mixed_req = launching.request("refuse-mixed-host-bash-and-oauth", &bash_pack);
    mixed_req.cells.push(CellRequest {
        cell_id: "oauth-cell".into(),
        label: String::new(),
        source: CellSource::Directory(pack.clone()),
        agent_slot: "monitor".into(),
        inference_profile_id: "p-codex".into(),
    });
    let mixed_error = freeze_with_archives(
        &launching.access,
        &mixed_req,
        FreezeEnv {
            isolation: Isolation::Process,
            archives: gents_core_packs::archives(),
            allow_node_oauth: true,
            containerized: false,
        },
    )
    .await
    .unwrap_err();
    assert!(
        refusal(&mixed_error).contains("host bash"),
        "mixing a host-bash cell with a node_oauth cell must be refused: {mixed_error:#}"
    );
    assert!(!launching
        .runs_dir()
        .join("refuse-mixed-host-bash-and-oauth")
        .exists());

    let mut container_req = launching.request("refuse-oauth-container", &pack);
    container_req.cells[0].inference_profile_id = "p-codex".into();
    let container_error = freeze_with_archives(
        &launching.access,
        &container_req,
        FreezeEnv {
            isolation: Isolation::Process,
            archives: gents_core_packs::archives(),
            allow_node_oauth: true,
            containerized: true,
        },
    )
    .await
    .unwrap_err();
    assert!(
        refusal(&container_error).contains("containerized"),
        "{container_error:#}"
    );
    assert!(!launching.runs_dir().join("refuse-oauth-container").exists());

    let frozen_bash_only = freeze_with_archives(
        &launching.access,
        &launching.request("batch-bash-only", &bash_pack),
        FreezeEnv {
            isolation: Isolation::Process,
            archives: gents_core_packs::archives(),
            allow_node_oauth: true,
            containerized: false,
        },
    )
    .await
    .unwrap();
    let ro_bash_pack = launching.pack("pack-bash-ro", "ReadOnly");
    let frozen_ro_bash = freeze_with_archives(
        &launching.access,
        &launching.request("batch-bash-ro", &ro_bash_pack),
        FreezeEnv {
            isolation: Isolation::Process,
            archives: gents_core_packs::archives(),
            allow_node_oauth: true,
            containerized: false,
        },
    )
    .await
    .unwrap();
    assert!(
        frozen_ro_bash.allows_host_bash(),
        "ReadOnly host bash must set allows_host_bash on FrozenRun"
    );

    let embedded_oauth_env = FreezeEnv {
        isolation: Isolation::Embedded,
        archives: gents_core_packs::archives(),
        allow_node_oauth: true,
        containerized: false,
    };
    let mut pinned_req = launching.request("allow-claude-work", &pack);
    pinned_req.cells[0].inference_profile_id = "p-claude-work".into();
    let frozen_pinned = freeze_with_archives(&launching.access, &pinned_req, embedded_oauth_env)
        .await
        .unwrap();
    assert!(frozen_pinned.uses_node_oauth());
    assert_eq!(
        frozen_pinned.cells[0]
            .node_oauth
            .as_ref()
            .unwrap()
            .account_count,
        1
    );
    for host_bash_run in [frozen_bash_only, frozen_ro_bash] {
        let batch_mixed_err =
            check_batch_node_oauth_isolation(&[host_bash_run, frozen_pinned.clone()]).unwrap_err();
        assert!(
            refusal(&batch_mixed_err).contains("host-bash"),
            "{batch_mixed_err:#}"
        );
    }

    let mut pool_req = launching.request("allow-claude-pool", &pack);
    pool_req.cells[0].inference_profile_id = "p-claude-pool".into();
    let frozen_pool = freeze_with_archives(&launching.access, &pool_req, embedded_oauth_env)
        .await
        .unwrap();
    assert_eq!(
        frozen_pool.cells[0]
            .node_oauth
            .as_ref()
            .unwrap()
            .account_count,
        2
    );

    let mut codex_req = launching.request("allow-codex", &pack);
    codex_req.cells[0].inference_profile_id = "p-codex".into();
    let frozen_codex = freeze_with_archives(&launching.access, &codex_req, embedded_oauth_env)
        .await
        .unwrap();
    assert_eq!(
        frozen_codex.cells[0]
            .node_oauth
            .as_ref()
            .unwrap()
            .account_count,
        1
    );

    let secrets = [
        ACCESS_CLAUDE_A,
        REFRESH_CLAUDE_A,
        ACCESS_CLAUDE_B,
        REFRESH_CLAUDE_B,
        ACCESS_CODEX,
        REFRESH_CODEX,
    ];
    for frozen in [&frozen_pinned, &frozen_pool, &frozen_codex] {
        let div_path = frozen.run_dir.join("divergences.json");
        let div_text = std::fs::read_to_string(&div_path).unwrap();
        let divergences: Vec<Divergence> = serde_json::from_str(&div_text).unwrap();
        assert!(
            divergences.iter().any(|d| d.kind == "node_oauth"),
            "expected node_oauth divergence in {divergences:#?}"
        );
        let serialized = serde_json::to_string(&frozen.cells[0].inference).unwrap();
        let debugged = format!("{:?}", frozen.cells[0].inference);
        for secret in secrets {
            assert!(!serialized.contains(secret), "secret leaked in JSON");
            assert!(!debugged.contains(secret), "secret leaked in Debug");
            assert!(!div_text.contains(secret), "secret leaked in divergences");
        }
        for entry in std::fs::read_dir(&frozen.run_dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                let contents = std::fs::read_to_string(&path).unwrap();
                for secret in secrets {
                    assert!(
                        !contents.contains(secret),
                        "secret leaked in {}",
                        path.display()
                    );
                }
            }
        }
    }
    let pool_div_text =
        std::fs::read_to_string(frozen_pool.run_dir.join("divergences.json")).unwrap();
    assert!(
        pool_div_text.contains("2 enabled accounts"),
        "pool divergence must record enabled account count: {pool_div_text}"
    );

    let denied_thaw = thaw(
        &launching.access,
        launching.owner(),
        "allow-claude-pool",
        &launching.runs_dir(),
        Isolation::Embedded,
    )
    .await
    .unwrap_err();
    assert!(
        refusal(&denied_thaw).contains("node_oauth"),
        "{denied_thaw:#}"
    );

    std::fs::remove_file(frozen_pool.run_dir.join("divergences.json")).unwrap();
    let allowed_thaw = thaw_with_archives(
        &launching.access,
        launching.owner(),
        "allow-claude-pool",
        &launching.runs_dir(),
        embedded_oauth_env,
    )
    .await
    .unwrap();
    assert_eq!(
        allowed_thaw.cells[0]
            .node_oauth
            .as_ref()
            .unwrap()
            .account_count,
        2
    );
    let thawed_divs: Vec<Divergence> = serde_json::from_str(
        &std::fs::read_to_string(allowed_thaw.run_dir.join("divergences.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(
        thawed_divs
            .iter()
            .filter(|d| d.kind == "node_oauth")
            .count(),
        1,
        "thawing must restore exactly one node_oauth divergence: {thawed_divs:#?}"
    );

    assert!(
        matches!(
            OAuthBrokerClient::new("http://localhost:9999".into(), "token".into()),
            Err(gents_inference::auth::credential::OAuthBrokerError::InvalidConfig(_))
        ),
        "OAuthBrokerClient must reject non-IP hostnames such as localhost"
    );

    let mut broker = crate::runner::oauth_broker::OAuthBrokerServer::start(
        launching.access.clone(),
        launching.owner().to_owned(),
    )
    .await
    .unwrap();
    let pinned_allowance = frozen_pinned.cells[0]
        .node_oauth
        .as_ref()
        .unwrap()
        .broker_allowance()
        .unwrap();
    let pool_allowance = frozen_pool.cells[0]
        .node_oauth
        .as_ref()
        .unwrap()
        .broker_allowance()
        .unwrap();
    let scoped_path = broker
        .issue_scoped_config(vec![pinned_allowance.clone()])
        .unwrap();
    let scoped_client = OAuthBrokerClient::from_file(&scoped_path).unwrap();
    let pinned_account = scoped_client
        .resolve_account(
            CLAUDE_OAUTH_PROVIDER,
            "https://api.anthropic.com",
            Some("work"),
        )
        .await
        .unwrap();
    assert_eq!(pinned_account.access_token, ACCESS_CLAUDE_A);
    assert!(
        matches!(
            scoped_client
                .resolve_account(
                    CHATGPT_CODEX_PROVIDER,
                    "https://chatgpt.com/backend-api/codex",
                    None,
                )
                .await,
            Err(
                gents_inference::auth::credential::OAuthBrokerError::Rejected {
                    kind: gents_inference::auth::credential::BrokerErrorKind::Forbidden,
                    ..
                }
            )
        ),
        "broker must refuse credentials outside frozen run allowances"
    );
    assert!(
        matches!(
            scoped_client
                .resolve_account(CLAUDE_OAUTH_PROVIDER, "https://evil.example", Some("work"))
                .await,
            Err(
                gents_inference::auth::credential::OAuthBrokerError::Rejected {
                    kind: gents_inference::auth::credential::BrokerErrorKind::Forbidden,
                    ..
                }
            )
        ),
        "broker must refuse requests targeting an unfrozen backend endpoint"
    );
    assert!(
        matches!(
            scoped_client
                .resolve_pool(CLAUDE_OAUTH_PROVIDER, "https://api.anthropic.com")
                .await,
            Err(
                gents_inference::auth::credential::OAuthBrokerError::Rejected {
                    kind: gents_inference::auth::credential::BrokerErrorKind::Forbidden,
                    ..
                }
            )
        ),
        "broker must refuse pool resolution when only a single account was frozen"
    );

    let config_path = broker.issue_scoped_config(vec![pool_allowance]).unwrap();
    assert_ne!(
        scoped_path, config_path,
        "distinct frozen allowances must receive distinct scoped broker configs"
    );
    let config_text = std::fs::read_to_string(&config_path).unwrap();
    for secret in secrets {
        assert!(
            !config_text.contains(secret),
            "broker config file must never contain OAuth tokens"
        );
    }
    let client = OAuthBrokerClient::from_file(&config_path).unwrap();
    let pool_accounts = client
        .resolve_pool(CLAUDE_OAUTH_PROVIDER, "https://api.anthropic.com")
        .await
        .unwrap();
    assert_eq!(pool_accounts.len(), 2);
    let pool_wire = serde_json::to_string(&pool_accounts).unwrap();
    for refresh in [REFRESH_CLAUDE_A, REFRESH_CLAUDE_B, REFRESH_CODEX] {
        assert!(
            !pool_wire.contains(refresh),
            "broker wire response must never expose refresh tokens"
        );
    }
    let pinned_account = client
        .resolve_account(
            CLAUDE_OAUTH_PROVIDER,
            "https://api.anthropic.com",
            Some("work"),
        )
        .await
        .unwrap();
    assert_eq!(pinned_account.access_token, ACCESS_CLAUDE_A);

    let parsed_cfg: gents_inference::auth::credential::BrokerConfigFile =
        serde_json::from_str(&config_text).unwrap();
    let bad_client = OAuthBrokerClient::new(parsed_cfg.url, "wrong-token".into()).unwrap();
    assert!(matches!(
        bad_client
            .resolve_pool(CLAUDE_OAUTH_PROVIDER, "https://api.anthropic.com")
            .await,
        Err(gents_inference::auth::credential::OAuthBrokerError::Unauthorized { .. })
    ));

    let trial_home = gents_documents::test_support::SignedHome::start(
        "brokered-claude-pool",
        gents_store::node_extension::Extensions::none(),
    )
    .await;
    gents_inference::auth::credential::attach_node_oauth_broker(
        &trial_home.node,
        Some(client.clone()),
    );
    let pool_client = gents_inference::clients::claude_subscription::ClaudeSubscriptionClient::build_pool(
        std::sync::Arc::default(),
        trial_home.node.clone(),
        trial_home.node_identity.did(),
        false,
    )
    .await
    .expect("brokered Claude pool client must build on a trial node with zero local OAuthCredential rows");
    assert_eq!(pool_client.account_count(), 2);
    drop(pool_client);
    trial_home.node.shutdown().await.unwrap();

    broker.shutdown().await;
    assert!(
        !config_path.exists(),
        "shutting down OAuthBrokerServer must delete its ephemeral config file"
    );
}
