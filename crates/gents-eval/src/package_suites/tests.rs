use super::*;
use gents_documents::read_desired_state_typed_in_txn;
use gents_pack::pack::{
    install_pack_documents, load_pack_install_config, DriftPolicy, InstalledVia, PackIdentity,
};
use gents_store::collection::Collection;

fn write_json(root: &Path, relative: &str, value: &Value) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
}

fn write_suite(dir: &Path, suite_id: &str, def_id: &str, cases: &[(&str, &str)], fixtures: Value) {
    let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
    let mut case_refs = Vec::new();
    for (stem, _) in cases {
        let rel = format!("cases/{stem}.json");
        assets.push(rel.clone());
        case_refs.push(format!("./{rel}"));
    }
    write_json(
        dir,
        "suite.json",
        &json!({ "id": suite_id, "title": suite_id, "coverage": ["synthetic"], "subject_fixtures": fixtures }),
    );
    write_json(
        dir,
        MANIFEST,
        &json!({
            "manifest_version": 1, "name": canonical_segment(suite_id, "suite"),
            "version": "0.1.0", "description": format!("Suite {suite_id}."),
            "authors": ["tests"], "assets": assets, "config": CONFIG,
        }),
    );
    std::fs::write(dir.join(README_FILE), format!("# {suite_id}\n")).unwrap();
    write_json(
        dir,
        CONFIG,
        &json!({ "eval_definitions": [{
            "definition_id": def_id, "comparability_version": 1,
            "subject": { "kind": "agent", "inference_slots": ["engineer"] },
            "cases": case_refs,
        }] }),
    );
    for (stem, split) in cases {
        let case_id = stem.replace('_', "-");
        write_json(
            dir,
            &format!("cases/{stem}.json"),
            &json!({
                "case_id": case_id, "split": split,
                "stages": [{
                    "stage_id": "ask",
                    "prompt": format!("Answer case {case_id} and keep ${{KEEP_LITERAL}} verbatim."),
                    "checks": [{ "check": "final_message_matches", "tier": "acceptance", "params": { "all": [{ "matches": "(?i)ok" }] } }]
                }]
            }),
        );
        write_json(
            dir,
            &format!("vectors/cases/{stem}.json"),
            &json!({ "synthetic_vector": true }),
        );
    }
}

fn inline_skill_and_target_fixture() -> Value {
    json!([{
        "name": "bench_skill",
        "why": "Inline skill and agent target referencing the Engineer slot.",
        "documents": {
            "skills": [{
                "skill_id": "bench-helper", "name": "Bench Helper",
                "description": "Synthetic skill fixture",
                "instructions": "Keep ${GENTS_PACK_NODE_DID} and $trial literal.",
                "tags": ["bench"]
            }],
            "agent_targets": [{
                "target_id": "bench-target", "target_node_did": "${GENTS_PACK_NODE_DID}",
                "name": "Bench Target", "description": "Synthetic target fixture",
                "agent_did": "gents:agent-slot:engineer"
            }]
        }
    }])
}

fn collect_relative_files(root: &Path) -> BTreeSet<String> {
    let mut files = BTreeSet::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.insert(
                    path.strip_prefix(root)
                        .unwrap()
                        .to_string_lossy()
                        .replace('\\', "/"),
                );
            }
        }
    }
    files
}

fn base_options(suites_dir: PathBuf, out_dir: PathBuf) -> PackageSuitesOptions {
    PackageSuitesOptions {
        suites_dir,
        suites: Vec::new(),
        splits: Vec::new(),
        pack_name: "gents_bench_test".to_owned(),
        version: DEFAULT_VERSION.to_owned(),
        description: None,
        tags: vec!["val28".to_owned()],
        out_dir,
        archive: None,
        force: false,
    }
}

#[test]
fn packages_validation_only_excludes_held_out_and_vectors_and_inlines_fixtures() {
    let ws = tempfile::tempdir().unwrap();
    let suites_root = ws.path().join("suites");
    let out_dir = ws.path().join("packaged");
    let archive_path = ws.path().join("gents_bench_test.pack");

    write_json(
        &suites_root,
        MATRIX_FILE,
        &json!({ "default": ["beta-suite", "alpha-suite"] }),
    );
    write_suite(
        &suites_root.join("alpha-suite"),
        "alpha-suite",
        "alpha-def",
        &[
            ("train_one", "train"),
            ("val_one", "validation"),
            ("secret_one", "held_out"),
        ],
        inline_skill_and_target_fixture(),
    );
    write_suite(
        &suites_root.join("beta-suite"),
        "beta-suite",
        "beta-def",
        &[("val_beta", "validation"), ("secret_beta", "held_out")],
        json!([]),
    );
    write_suite(
        &suites_root.join("train-only"),
        "train-only",
        "train-only-def",
        &[("only_train", "train"), ("only_secret", "held_out")],
        json!([]),
    );
    std::fs::create_dir_all(suites_root.join("alpha-suite/.git")).unwrap();
    std::fs::write(
        suites_root.join("alpha-suite/.git/HEAD"),
        "ref: refs/heads/main\n",
    )
    .unwrap();

    let mut options = base_options(suites_root, out_dir.clone());
    options.archive = Some(archive_path.clone());
    let report = package_suites(&options).unwrap();

    assert_eq!(report.pack_name, "gents_bench_test");
    assert_eq!(report.splits, vec![EvalSplit::Validation]);
    assert_eq!(report.total_cases, 2);
    assert_eq!(report.skipped_suites, vec!["train-only"]);
    assert_eq!(
        report
            .suites
            .iter()
            .map(|s| (s.id.as_str(), s.cases, s.subject_fixtures))
            .collect::<Vec<_>>(),
        vec![("beta-suite", 1, 0), ("alpha-suite", 1, 1)]
    );
    assert!(report.archive_digest.is_some());

    let readme = std::fs::read_to_string(out_dir.join(README_FILE)).unwrap();
    assert!(!readme.contains("train-only"), "{readme}");

    let emitted = collect_relative_files(&out_dir);
    assert_eq!(
        emitted,
        BTreeSet::from([
            "README.md".to_owned(),
            "cases/alpha_suite/val_one.json".to_owned(),
            "cases/beta_suite/val_beta.json".to_owned(),
            "manifest.json".to_owned(),
            "pack_config.json".to_owned(),
        ])
    );

    let manifest: PackManifest =
        serde_json::from_slice(&std::fs::read(out_dir.join(MANIFEST)).unwrap()).unwrap();
    let config = load_pack_config(
        &manifest,
        &PackInstallOptions {
            node_did: "did:key:other-installer".to_owned(),
        },
        &|path| Ok(std::fs::read(out_dir.join(path))?),
        &|_| None,
    )
    .unwrap();
    assert_eq!(config.eval_definitions.len(), 2);
    for def in &config.eval_definitions {
        assert!(def.cases.iter().all(|c| c.split == EvalSplit::Validation));
        assert!(def.tags.contains(&"val28".to_owned()));
    }
    let alpha = config
        .eval_definitions
        .iter()
        .find(|def| def.definition_id == "alpha-def")
        .unwrap();
    assert!(alpha.tags.contains(&"suite:alpha-suite".to_owned()));
    assert_eq!(
        alpha.cases[0].stages[0].prompt,
        "Answer case val-one and keep ${KEEP_LITERAL} verbatim."
    );
    assert_eq!(alpha.subject.subject_fixtures.len(), 1);

    let subject_files = build_subject_for_definition(alpha, SubjectCommandExecution::Off).unwrap();
    validate_subject_files(&subject_files).unwrap();
    let subject_config: Value = serde_json::from_slice(&subject_files[CONFIG]).unwrap();
    assert!(
        subject_config["skills"]
            .as_array()
            .unwrap()
            .iter()
            .any(|s| {
                s["skill_id"] == "bench-helper"
                    && s["instructions"] == "Keep ${GENTS_PACK_NODE_DID} and $trial literal."
            }),
        "{subject_config}"
    );

    let archive = PackArchive::from_bytes(&std::fs::read(&archive_path).unwrap()).unwrap();
    assert_eq!(archive.manifest().name, "gents_bench_test");
    assert_eq!(archive.digest(), report.archive_digest.as_deref().unwrap());
}

#[test]
fn refuses_held_out_split_with_typed_error() {
    let ws = tempfile::tempdir().unwrap();
    let suites_root = ws.path().join("suites");
    write_suite(
        &suites_root.join("desk"),
        "desk",
        "desk",
        &[("val_a", "validation"), ("held_a", "held_out")],
        json!([]),
    );
    let mut options = base_options(suites_root, ws.path().join("nested/out"));
    options.splits = vec![EvalSplit::Validation, EvalSplit::HeldOut];
    assert!(matches!(
        package_suites(&options),
        Err(PackageSuitesError::HeldOutForbidden)
    ));
    assert!(!ws.path().join("nested").exists());
}

#[test]
fn refuses_external_asset_and_invalid_subject_fixtures_without_touching_disk() {
    let ws = tempfile::tempdir().unwrap();
    let suites_root = ws.path().join("suites");
    let suite_dir = suites_root.join("with-asset");
    write_suite(
        &suite_dir,
        "with-asset",
        "with-asset",
        &[("val_a", "validation")],
        json!([{ "name": "external_file", "why": "References disk file.", "assets": ["fixtures/extra.txt"] }]),
    );
    std::fs::create_dir_all(suite_dir.join("fixtures")).unwrap();
    std::fs::write(suite_dir.join("fixtures/extra.txt"), "external").unwrap();
    assert!(matches!(
        package_suites(&base_options(suites_root, ws.path().join("never1/out"))),
        Err(PackageSuitesError::InvalidDefinition { .. })
    ));
    assert!(!ws.path().join("never1").exists());

    let broken_root = ws.path().join("broken_subject");
    write_suite(
        &broken_root.join("bad-sidecar"),
        "bad-sidecar",
        "bad-sidecar",
        &[("val_a", "validation")],
        json!([{
            "name": "missing_prompt", "why": "Undeclared sidecar.",
            "documents": { "skills": [{ "skill_id": "broken", "name": "Broken", "description": "Missing", "instructions": "./skills/missing.md" }] }
        }]),
    );
    assert!(matches!(
        package_suites(&base_options(broken_root, ws.path().join("never2/out"))),
        Err(PackageSuitesError::InvalidSubject { .. })
    ));
    assert!(!ws.path().join("never2").exists());

    let missing_case_asset = ws.path().join("missing_case_asset");
    write_suite(
        &missing_case_asset.join("needs-asset"),
        "needs-asset",
        "needs-asset",
        &[("val_a", "validation")],
        json!([]),
    );
    write_json(
        &missing_case_asset.join("needs-asset"),
        "cases/val_a.json",
        &json!({
            "case_id": "val-a", "split": "validation",
            "fixtures": { "assets": ["fixtures/missing.txt"] },
            "stages": [{ "stage_id": "ask", "prompt": "Reply ok.", "checks": [{ "check": "final_message_matches", "tier": "acceptance", "params": { "all": [{ "matches": "(?i)ok" }] } }] }]
        }),
    );
    assert!(matches!(
        package_suites(&base_options(
            missing_case_asset,
            ws.path().join("never3/out")
        )),
        Err(PackageSuitesError::InvalidSubject { .. })
    ));
    assert!(!ws.path().join("never3").exists());
}

#[test]
fn refuses_fixture_conflict_foreign_origin_tag_and_suite_dir_collision() {
    let ws = tempfile::tempdir().unwrap();
    let conflict_root = ws.path().join("conflict");
    let suite_dir = conflict_root.join("desk");
    write_suite(
        &suite_dir,
        "desk",
        "desk",
        &[("val_a", "validation")],
        json!([{ "name": "shared", "why": "From suite.json" }]),
    );
    write_json(
        &suite_dir,
        CONFIG,
        &json!({ "eval_definitions": [{
            "definition_id": "desk", "comparability_version": 1,
            "subject": { "kind": "agent", "inference_slots": ["engineer"], "subject_fixtures": [{ "name": "shared", "why": "Different" }] },
            "cases": ["./cases/val_a.json"]
        }] }),
    );
    assert!(matches!(
        package_suites(&base_options(conflict_root, ws.path().join("out_c"))),
        Err(PackageSuitesError::SubjectFixtureConflict { .. })
    ));

    let origin_root = ws.path().join("origin");
    write_suite(
        &origin_root.join("desk"),
        "desk",
        "desk",
        &[("val_a", "validation")],
        json!([]),
    );
    let mut opts = base_options(origin_root, ws.path().join("out_o"));
    opts.tags.push("gents:pack:other/pack".to_owned());
    assert!(matches!(
        package_suites(&opts),
        Err(PackageSuitesError::InvalidOriginTag { .. })
    ));

    let collision_root = ws.path().join("collision");
    write_suite(
        &collision_root.join("a-b"),
        "a-b",
        "a-b",
        &[("val_one", "validation")],
        json!([]),
    );
    write_suite(
        &collision_root.join("a_b"),
        "a_b",
        "a_b",
        &[("val_two", "validation")],
        json!([]),
    );
    assert!(matches!(
        package_suites(&base_options(collision_root, ws.path().join("out_col"))),
        Err(PackageSuitesError::AssetPathCollision { .. })
    ));
}

#[test]
fn refuses_overlapping_output_and_symlinked_archive_inside_output() {
    let ws = tempfile::tempdir().unwrap();
    let suites_root = ws.path().join("suites");
    write_suite(
        &suites_root.join("desk"),
        "desk",
        "desk",
        &[("val_a", "validation")],
        json!([]),
    );

    let mut inside_suites = base_options(suites_root.clone(), suites_root.join("desk"));
    inside_suites.force = true;
    assert!(matches!(
        package_suites(&inside_suites),
        Err(PackageSuitesError::UnsafePath { .. })
    ));

    let mut archive_in_suites = base_options(suites_root.clone(), ws.path().join("out"));
    archive_in_suites.archive = Some(suites_root.join("desk/suite.json"));
    archive_in_suites.force = true;
    assert!(matches!(
        package_suites(&archive_in_suites),
        Err(PackageSuitesError::UnsafePath { .. })
    ));

    #[cfg(unix)]
    {
        let real_dir = ws.path().join("real");
        let alias_dir = ws.path().join("alias");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::os::unix::fs::symlink(&real_dir, &alias_dir).unwrap();
        let mut aliased = base_options(suites_root, real_dir.join("pack"));
        aliased.archive = Some(alias_dir.join("pack/manifest.json"));
        assert!(matches!(
            package_suites(&aliased),
            Err(PackageSuitesError::UnsafePath { .. })
        ));
    }
}

#[test]
fn single_suite_directory_works_and_force_replaces_non_empty_out_dir() {
    let ws = tempfile::tempdir().unwrap();
    let single_dir = ws.path().join("single-suite");
    write_suite(
        &single_dir,
        "single-suite",
        "single-def",
        &[("val_only", "validation"), ("held_only", "held_out")],
        inline_skill_and_target_fixture(),
    );

    let out_dir = ws.path().join("out");
    std::fs::create_dir_all(&out_dir).unwrap();
    std::fs::write(out_dir.join("stale.txt"), "stale").unwrap();

    let mut options = base_options(single_dir, out_dir.clone());
    assert!(matches!(
        package_suites(&options),
        Err(PackageSuitesError::OutputNotEmpty(_))
    ));
    assert!(out_dir.join("stale.txt").is_file());

    options.force = true;
    let report = package_suites(&options).unwrap();
    assert_eq!(report.suites.len(), 1);
    assert_eq!(report.suites[0].id, "single-suite");
    assert_eq!(report.total_cases, 1);
    assert!(!out_dir.join("stale.txt").exists());
    assert!(out_dir.join("cases/single_suite/val_only.json").is_file());
}

#[nuclei::test]
async fn packaged_pack_installs_cleanly_through_pack_install_loader_into_signed_home() {
    let ws = tempfile::tempdir().unwrap();
    let suites_root = ws.path().join("suites");
    let archive_path = ws.path().join("bench_pack.pack");
    write_suite(
        &suites_root.join("agent-config"),
        "agent-config",
        "agent-config",
        &[
            ("train_case", "train"),
            ("val_case", "validation"),
            ("held_case", "held_out"),
        ],
        inline_skill_and_target_fixture(),
    );

    let mut options = base_options(suites_root, ws.path().join("bench_pack"));
    options.pack_name = "bench_install_test".to_owned();
    options.archive = Some(archive_path.clone());
    assert_eq!(package_suites(&options).unwrap().total_cases, 1);

    let archive = PackArchive::from_bytes(&std::fs::read(&archive_path).unwrap()).unwrap();
    let (db, _user, access) = gents_documents::test_support::SignedHome::start(
        "package-suites-install",
        gents_observe::lifecycle_hooks::composition(),
    )
    .await
    .into_parts();
    let owner = db.node_identity.did().to_owned();

    let bound = load_pack_install_config(
        &access,
        archive.manifest(),
        &PackInstallOptions {
            node_did: owner.clone(),
        },
        &|path| Ok(archive.asset(path)?.to_vec()),
        &|_| None,
        InstalledVia::Operator,
    )
    .await
    .unwrap();
    let config = bound
        .bind_inference(archive.manifest(), &BTreeMap::new())
        .unwrap();
    let mut identity =
        PackIdentity::new(archive.manifest(), archive.digest().to_owned(), Vec::new());
    identity.installation_doc_id = bound.installation_doc_id;
    identity.agent_bindings = bound.agent_bindings;

    let installed = install_pack_documents(
        &access,
        &owner,
        &identity,
        &config,
        DriftPolicy::Overwrite,
        &gents_inference::resolved::ProviderProfilePolicy,
    )
    .await
    .unwrap();
    assert_eq!(installed.created.len(), 1);

    let stored: EvalDefinition = access
        .transact_readonly("package_suites.verify_installed", |txn| {
            let owner = owner.clone();
            Box::pin(async move {
                read_desired_state_typed_in_txn(
                    txn,
                    Collection::EvalDefinition,
                    &owner,
                    "agent-config",
                )
                .await
            })
        })
        .await
        .unwrap()
        .expect("packaged EvalDefinition must exist in DefraDB");

    assert_eq!(stored.definition_id, "agent-config");
    assert_eq!(stored.cases.len(), 1);
    assert_eq!(stored.cases[0].case_id, "val-case");
    assert_eq!(stored.cases[0].split, EvalSplit::Validation);
    assert!(stored.tags.contains(&"suite:agent-config".to_owned()));
    assert!(stored.tags.contains(&"val28".to_owned()));
    assert_eq!(stored.subject.subject_fixtures.len(), 1);

    let subject_files =
        build_subject_for_definition(&stored, SubjectCommandExecution::Off).unwrap();
    validate_subject_files(&subject_files).unwrap();
    let subject_config: Value = serde_json::from_slice(&subject_files[CONFIG]).unwrap();
    assert!(
        subject_config["agent_targets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["target_id"] == "bench-target"
                && t["agent_did"] == "gents:agent-slot:engineer"),
        "{subject_config}"
    );
}
