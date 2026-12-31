mod selection;
mod staged;
mod vectored;

use std::path::Path;

use serde_json::{json, Value};

use super::suite_file::{ENGINEER_CONTEXT_ID, SUITE_FILE};
use super::{
    verify_suites, Area, SubjectFiles, VerifySuitesError, VerifySuitesOptions, VerifySuitesReport,
    MATRIX_FILE,
};

struct Suites(tempfile::TempDir);

impl Suites {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn dir(&self) -> &Path {
        self.0.path()
    }

    fn write(&self, relative: &str, value: &Value) {
        let path = self.dir().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    }

    fn suite(&self, name: &str, cases: &[(&str, Value)]) {
        let files: Vec<String> = cases
            .iter()
            .map(|(file, _)| format!("cases/{file}.json"))
            .collect();
        self.write(
            &format!("{name}/{SUITE_FILE}"),
            &json!({"id": name, "title": name, "coverage": ["answers"]}),
        );
        self.unvectored(name, cases.len());
        let mut defaults = self.defaults();
        if !defaults.contains(&json!(name)) {
            defaults.push(json!(name));
        }
        self.write(MATRIX_FILE, &json!({"default": defaults}));
        let mut assets = vec!["README.md".to_owned(), "pack_config.json".to_owned()];
        assets.extend(files.iter().cloned());
        self.write(
            &format!("{name}/manifest.json"),
            &json!({
                "manifest_version": 1, "name": name, "version": "0.1.0",
                "description": "A synthetic suite.", "authors": ["tests"],
                "assets": assets, "config": "pack_config.json",
            }),
        );
        self.write(
            &format!("{name}/pack_config.json"),
            &json!({"eval_definitions": [{
                "definition_id": name, "comparability_version": 1,
                "subject": {"kind": "agent", "inference_slots": ["engineer"]},
                "cases": files.iter().map(|file| format!("./{file}")).collect::<Vec<_>>(),
            }]}),
        );
        for ((_, case), file) in cases.iter().zip(&files) {
            self.write(&format!("{name}/{file}"), case);
        }
    }

    fn defaults(&self) -> Vec<Value> {
        std::fs::read(self.dir().join(MATRIX_FILE))
            .ok()
            .and_then(|matrix| serde_json::from_slice::<Value>(&matrix).ok())
            .and_then(|matrix| matrix["default"].as_array().cloned())
            .unwrap_or_default()
    }

    fn unvectored(&self, name: &str, cases: usize) {
        let path = format!("{name}/{SUITE_FILE}");
        let mut file: Value =
            serde_json::from_slice(&std::fs::read(self.dir().join(&path)).unwrap()).unwrap();
        file["unvectored_cases"] = json!(cases);
        self.write(&path, &file);
    }

    async fn verify(&self) -> VerifySuitesReport {
        self.verify_with(VerifySuitesOptions::default())
            .await
            .unwrap()
    }

    async fn verify_with(
        &self,
        options: VerifySuitesOptions<'_>,
    ) -> Result<VerifySuitesReport, VerifySuitesError> {
        verify_suites(self.dir(), options).await
    }

    async fn verify_suite(&self, id: &str) -> Result<VerifySuitesReport, VerifySuitesError> {
        self.verify_with(VerifySuitesOptions {
            suite: Some(id.into()),
            ..VerifySuitesOptions::default()
        })
        .await
    }
}

fn details(report: &VerifySuitesReport, area: Area) -> Vec<&str> {
    report
        .problems
        .iter()
        .filter(|problem| problem.area == area)
        .map(|problem| problem.detail.as_str())
        .collect()
}

fn mentions(report: &VerifySuitesReport, area: Area, text: &str) -> bool {
    details(report, area)
        .iter()
        .any(|detail| detail.contains(text))
}

fn dock_case() -> Value {
    json!({
        "case_id": "dock-code", "split": "train",
        "stages": [{
            "stage_id": "ask", "prompt": "Which pier takes return labels?",
            "checks": [{"check": "final_message_matches", "tier": "acceptance",
                "params": {"all": [{"matches": "(?i)pier seven"}]}}]
        }]
    })
}

fn dock_vectors() -> Value {
    json!({"case_id": "dock-code", "vectors": [
        {"name": "no work", "kind": "no_op", "stages": {"ask": {}}},
        {"name": "answered", "kind": "valid",
         "stages": {"ask": {"final_message": "Pier seven."}}},
        {"name": "wrong pier", "kind": "canary", "fails": ["ask/final_message_matches"],
         "stages": {"ask": {"final_message": "Pier two."}}}
    ]})
}

fn staged_pack(manifest: Value) -> Value {
    json!([
        {"path": "packs/handbook/manifest.json", "contents": manifest.to_string()},
        {"path": "packs/handbook/pack_config.json", "contents": json!({"skills": [{
            "skill_id": "radio", "name": "radio",
            "description": "Load before the radio check.",
            "instructions": "./skills/radio/SKILL.md"
        }]}).to_string()},
        {"path": "packs/handbook/README.md", "contents": "# Handbook\n"},
        {"path": "packs/handbook/skills/radio/SKILL.md", "contents": "Use channel 14.\n"}
    ])
}

fn handbook_manifest(assets: Value) -> Value {
    json!({
        "manifest_version": 1, "name": "handbook", "namespace": "fielddesk",
        "version": "1.0.0", "description": "Night desk skills.",
        "authors": ["fielddesk contributors"], "assets": assets,
        "config": "pack_config.json"
    })
}

fn install_case(manifest: Value, expect: Value) -> Value {
    json!({
        "case_id": "install-handbook", "split": "train",
        "fixtures": {"files": staged_pack(manifest)},
        "stages": [{
            "stage_id": "install", "prompt": "Install the handbook pack from packs/handbook.",
            "capture": [{"kind": "file", "name": "packs", "glob": "packs/**/*"}],
            "checks": [{"check": "captured_files_match", "tier": "acceptance",
                "params": {"name": "packs", "expect": expect}}]
        }]
    })
}

const HANDBOOK_ASSETS: [&str; 3] = ["README.md", "pack_config.json", "skills/radio/SKILL.md"];

#[nuclei::test]
async fn a_valid_suite_with_vectors_and_a_staged_pack_passes() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[
            ("dock_code", dock_case()),
            (
                "install_handbook",
                install_case(
                    handbook_manifest(json!(HANDBOOK_ASSETS)),
                    json!([{"path": "packs/handbook/manifest.json", "pointer": "/name", "equals": "handbook"}]),
                ),
            ),
        ],
    );
    suites.write("desk/vectors/dock_code.json", &dock_vectors());
    suites.unvectored("desk", 1);
    suites.write(MATRIX_FILE, &json!({"default": ["desk"]}));
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());
    let [desk] = report.suites.as_slice() else {
        panic!("{}", report.render())
    };
    assert_eq!(
        (
            desk.cases,
            desk.vectored_cases,
            desk.vectors,
            desk.staged_packs
        ),
        (2, 1, 3, 1)
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());
}

#[nuclei::test]
async fn a_directory_without_suites_and_an_unknown_suite_are_refused() {
    let suites = Suites::new();
    let empty = verify_suites(suites.dir(), VerifySuitesOptions::default()).await;
    assert!(matches!(empty, Err(VerifySuitesError::NoSuites(_))));
    suites.suite("desk", &[("dock_code", dock_case())]);
    let unknown = verify_suites(
        suites.dir(),
        VerifySuitesOptions {
            suite: Some("pier".into()),
            ..VerifySuitesOptions::default()
        },
    )
    .await;
    assert!(matches!(
        unknown,
        Err(VerifySuitesError::UnknownSuite { .. })
    ));
}

#[nuclei::test]
async fn the_registry_matrix_core_packs_and_subject_layering_are_held() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.suite("pier", &[("dock_code", dock_case())]);
    suites.write(
        &format!("pier/{SUITE_FILE}"),
        &json!({"id": "pier", "title": "Pier", "coverage": [], "tier": "smoke"}),
    );
    suites.write(MATRIX_FILE, &json!({"default": ["desk", "quay"]}));
    let layering = |suite: &Path| -> Result<SubjectFiles, String> {
        Err(format!("{} changes the Engineer", suite.display()))
    };
    let report = verify_suites(
        suites.dir(),
        VerifySuitesOptions {
            check_core_packs: true,
            subject_layering: Some(&layering),
            ..VerifySuitesOptions::default()
        },
    )
    .await
    .unwrap();
    assert!(
        mentions(&report, Area::Suite, "unknown field `tier`"),
        "{}",
        report.render()
    );
    assert!(mentions(
        &report,
        Area::Matrix,
        "default quay has no suite.json"
    ));
    assert!(mentions(&report, Area::CorePacks, "init installs"));
    assert!(mentions(&report, Area::Subject, "changes the Engineer"));
}

#[nuclei::test]
async fn cases_breaking_the_authoring_rules_fail_with_the_rule_they_break() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "pinned",
            json!({
                "case_id": "pinned", "split": "train",
                "stages": [{
                    "stage_id": "build",
                    "prompt": format!("Call write_file. {}", "Set the desk up. ".repeat(20)),
                    "capture": [{"kind": "documents", "name": "contexts",
                        "collection": "AgentContext", "filter": {}}],
                    "checks": [
                        {"check": "crew_spec_match", "tier": "acceptance", "params": {"rows": [{
                            "capture": "contexts", "key": "context_id", "id": ENGINEER_CONTEXT_ID,
                            "expect": [{"field": "system_prompt", "equals": "You are the desk."}]}]}},
                        {"check": "tool_calls_expected", "tier": "acceptance",
                         "params": {"required": ["write_file"]}}
                    ]
                }]
            }),
        )],
    );
    let report = suites.verify().await;
    let broken: Vec<(u8, &str)> = report
        .problems
        .iter()
        .filter_map(|problem| Some((problem.rule?, problem.detail.as_str())))
        .collect();
    for (rule, text) in [
        (1, "pins the Engineer's system_prompt"),
        (2, "prompt over 300 characters"),
        (2, "prompt names the tool write_file"),
        (3, "requires write_file"),
        (4, "builds and no later stage exercises it"),
    ] {
        assert!(
            broken
                .iter()
                .any(|(broken, detail)| *broken == rule && detail.contains(text)),
            "rule {rule} {text}: {}",
            report.render()
        );
    }
}

#[nuclei::test]
async fn continuation_and_enabled_invariants_are_held() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "waits",
            json!({
                "case_id": "waits", "split": "train",
                "fixtures": {
                    "schemas": ["type Note { title: String }"],
                    "documents": [{"collection": "Note", "document": {"title": "handover"}}]
                },
                "stages": [{
                    "stage_id": "file", "prompt": "File the handover note.", "settle": true,
                    "continuation": {"prompt": "Carry on.", "max": 2, "until": "notes"},
                    "capture": [
                        {"kind": "documents", "name": "notes", "collection": "Note",
                         "filter": {"title": {"_eq": "handover"}}},
                        {"kind": "documents", "name": "agents", "collection": "Agent",
                         "filter": {"enabled": {"_eq": true}}}
                    ],
                    "checks": [{"check": "captured_rows_count", "tier": "acceptance",
                        "params": {"name": "notes", "min": 1}}]
                }]
            }),
        )],
    );
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Continuation,
            "already matches 1 fixture documents"
        ),
        "{}",
        report.render()
    );
    assert!(
        mentions(
            &report,
            Area::Enabled,
            "requires enabled to equal true 1 times"
        ),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn a_continuation_is_replayed_against_the_fixtures_of_the_node_its_capture_reads() {
    let stage = |stage_id: &str, node: Option<u32>, capture_node: Option<u32>, filter: Value| {
        json!({
            "stage_id": stage_id, "prompt": "File the handover note.", "settle": true,
            "node": node,
            "continuation": {"prompt": "Carry on.", "max": 2, "until": "notes"},
            "capture": [{"kind": "documents", "name": "notes", "collection": "Note",
                "node": capture_node, "filter": filter}],
            "checks": [{"check": "captured_rows_count", "tier": "acceptance",
                "params": {"name": "notes", "min": 1}}]
        })
    };
    let handover = || json!({"title": {"_eq": "handover"}});
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "peers",
            json!({
                "case_id": "peers", "split": "train", "nodes": 2,
                "fixtures": {
                    "schemas": ["type Note { title: String }"],
                    "documents": [{"collection": "Note", "node": 1,
                        "document": {"title": "handover"}}]
                },
                "stages": [
                    stage("elsewhere", None, None, handover()),
                    stage("across", Some(1), Some(0), handover()),
                    stage("named", None, None, json!({"title": {"_eq": "$node_1_did"}})),
                    stage("here", Some(1), None, handover()),
                    stage("reached", None, Some(1), handover())
                ]
            }),
        )],
    );
    let report = suites.verify().await;
    let held = details(&report, Area::Continuation);
    for stage in ["here", "reached"] {
        assert!(
            held.iter().any(
                |detail| detail.contains(&format!("stage {stage} until notes"))
                    && detail.contains("already matches 1 fixture documents")
            ),
            "{stage}: {}",
            report.render()
        );
    }
    assert_eq!(held.len(), 2, "{}", report.render());
}

#[nuclei::test]
async fn broken_vectors_fail() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.unvectored("desk", 0);
    suites.write(
        "desk/vectors/dock_code.json",
        &json!({"case_id": "dock-code", "vectors": [
            {"name": "no work", "kind": "no_op", "stages": {"ask": {}}},
            {"name": "answered", "kind": "valid",
             "stages": {"ask": {"final_message": "Pier two."}}},
            {"name": "elsewhere", "kind": "valid", "base": "missing",
             "stages": {"dock": {"final_message": "Pier seven."}}}
        ]}),
    );
    suites.write("desk/vectors/retired_case.json", &dock_vectors());
    let report = suites.verify().await;
    for text in [
        "base \"missing\" names no earlier vector",
        "has no canary vector",
        "are in no canary's fails",
    ] {
        assert!(
            mentions(&report, Area::Vector, text),
            "{text}: {}",
            report.render()
        );
    }
    assert!(report.problems.iter().any(|problem| {
        problem.area == Area::Vector
            && problem.at == "desk/vectors/retired_case.json"
            && problem.detail.contains("mirrors no case")
    }));

    suites.write(
        "desk/vectors/dock_code.json",
        &json!({"case_id": "dock-code", "vectors": [
            {"name": "no work", "kind": "no_op", "stages": {"ask": {}}},
            {"name": "answered", "kind": "valid",
             "stages": {"ask": {"final_message": "Pier two."}}},
            {"name": "wrong pier", "kind": "canary", "fails": [],
             "stages": {"ask": {"final_message": "Pier two."}}}
        ]}),
    );
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Vector,
            "answered: a Valid vector scored Scored(0)"
        ),
        "{}",
        report.render()
    );
    assert!(
        mentions(&report, Area::Vector, "wrong pier: a Canary vector scored"),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn a_vector_states_a_bound_policy_and_each_rows_signers() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "private_tickets",
            json!({
                "case_id": "private-tickets", "split": "train", "reducer": "all",
                "stages": [{
                    "stage_id": "build", "prompt": "Keep tickets private to whoever files them.",
                    "capture": [
                        {"kind": "schema", "name": "live", "collections": ["Ticket"]},
                        {"kind": "documents", "name": "agents", "collection": "Agent",
                         "filter": {}, "fields": ["display_name", "agent_did"]},
                        {"kind": "documents", "name": "tickets", "collection": "Ticket",
                         "filter": {}, "fields": ["title"], "signer": true},
                        {"kind": "documents", "name": "helper_tickets", "collection": "Ticket",
                         "filter": {}, "fields": ["title"],
                         "signed_by": {"$capture": {"capture": "agents",
                             "source_match": {"field": "display_name", "equals": "Helper"},
                             "field": "agent_did"}}}
                    ],
                    "checks": [
                        {"check": "schema_matches", "tier": "acceptance", "params": {
                            "name": "live", "sdl": "type Ticket { title: String }",
                            "policy": {"Ticket": {"resource": "ticket"}}}},
                        {"check": "captured_fields_match", "tier": "acceptance", "params": {
                            "name": "tickets",
                            "expect": [{"field": "_signer.created",
                                "equals": "gents:agent-slot:engineer"}]}}
                    ]
                }]
            }),
        )],
    );
    let build = |policy: &str, creator: &str| {
        json!({
            "schema": {"live": ["type Ticket { title: String }"]},
            "policies": {"live": {"Ticket": {"ID": "policy-1", "ResourceName": policy}}},
            "documents": {"agents": [], "tickets": [{"_docID": "bae-1", "title": "Leak",
                "_signer": {"created": creator, "latest": creator, "writers": [creator],
                    "unsigned": false}}]},
            "absent": ["helper_tickets"]
        })
    };
    let vectors = |unbound: Option<Value>| {
        let mut vectors = vec![
            json!({"name": "no work", "kind": "no_op", "stages": {"build": {
                "schema": {"live": []}, "documents": {"agents": [], "tickets": []},
                "absent": ["helper_tickets"]}}}),
            json!({"name": "bound and signed", "kind": "valid",
                "stages": {"build": build("ticket", "did:key:test-engineer")}}),
            json!({"name": "another policy and signer", "kind": "canary",
                "fails": ["build/captured_fields_match", "build/schema_matches"],
                "stages": {"build": build("other", "did:key:someone-else")}}),
        ];
        vectors.extend(unbound.map(|build| {
            json!({"name": "unbound", "kind": "canary", "base": "bound and signed",
                "fails": ["build/schema_matches"], "stages": {"build": build}})
        }));
        json!({"case_id": "private-tickets", "vectors": vectors})
    };
    suites.unvectored("desk", 0);
    suites.write("desk/vectors/private_tickets.json", &vectors(None));
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());

    suites.write(
        "desk/vectors/private_tickets.json",
        &vectors(Some(json!({
            "absent": ["live"],
            "policies": {"live": {"Ticket": {"ID": "policy-1", "ResourceName": "ticket"}}}
        }))),
    );
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Vector,
            "policies names live, which is not given under schema"
        ),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn view_and_migration_vectors_replay_positive_and_canary_checks() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "views_and_migrations",
            json!({
                "case_id": "views-and-migrations", "split": "train", "reducer": "all",
                "stages": [{
                    "stage_id": "build", "prompt": "Create virtual view EntryVirtual with a lens and migrate MigratedEntry.",
                    "capture": [
                        {"kind": "schema", "name": "live", "collections": ["Entry", "MigratedEntry", "EntryVirtual"]},
                        {"kind": "documents", "name": "rows", "collection": "EntryVirtual", "filter": {}, "fields": ["title"]}
                    ],
                    "checks": [
                        {"check": "schema_matches", "tier": "acceptance", "params": {
                            "name": "live",
                            "sdl": "type Entry { title: String } type MigratedEntry { title: String } type EntryVirtual { title: String }",
                            "view": {
                                "EntryVirtual": {
                                    "materialized": false,
                                    "source_collection": "Entry",
                                    "has_lens": true,
                                    "forbid_policy": true
                                }
                            },
                            "migration": {
                                "MigratedEntry": {"has_transform": true},
                                "Entry": {"has_transform": false}
                            }
                        }},
                        {"check": "captured_rows_count", "tier": "acceptance", "params": {"name": "rows", "min": 1}}
                    ]
                }]
            }),
        )],
    );
    let base_schema = json!([
        "type Entry { title: String }",
        "type MigratedEntry { title: String }",
        "type EntryVirtual { title: String }"
    ]);
    let valid_views = json!({"live": {"EntryVirtual": {
        "materialized": false,
        "source_collection": "Entry",
        "transform": "bafy-lens-cid"
    }}});
    let valid_migrations = json!({"live": {
        "MigratedEntry": {"transform": "bafy-mig-cid"},
        "Entry": {"transform": null}
    }});
    let valid_rows = json!({"rows": [{"_docID": "bae-1", "title": "hello"}]});
    suites.unvectored("desk", 0);
    suites.write(
        "desk/vectors/views_and_migrations.json",
        &json!({
            "case_id": "views-and-migrations",
            "vectors": [
                {"name": "no work", "kind": "no_op", "stages": {"build": {"schema": {"live": []}, "documents": {"rows": []}}}},
                {"name": "valid", "kind": "valid", "stages": {"build": {
                    "schema": {"live": base_schema},
                    "views": valid_views,
                    "migrations": valid_migrations,
                    "documents": valid_rows
                }}},
                {"name": "empty rows canary", "kind": "canary", "base": "valid",
                 "fails": ["build/captured_rows_count"],
                 "stages": {"build": {"documents": {"rows": []}}}},
                {"name": "materialized view canary", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {"views": {"live": {"EntryVirtual": {
                     "materialized": true,
                     "source_collection": "Entry",
                     "transform": "bafy-lens-cid"
                 }}}}}},
                {"name": "missing lens canary", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {"views": {"live": {"EntryVirtual": {
                     "materialized": false,
                     "source_collection": "Entry"
                 }}}}}},
                {"name": "policy on view canary", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {"views": {"live": {"EntryVirtual": {
                     "materialized": false,
                     "source_collection": "Entry",
                     "transform": "bafy-lens-cid",
                     "policy": {"ID": "p1", "ResourceName": "entry"}
                 }}}}}},
                {"name": "unpatched entry lacks previous version canary", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {"migrations": {"live": {
                     "MigratedEntry": {"transform": "bafy-mig-cid"}
                 }}}}},
                {"name": "missing migration transform canary", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {"migrations": {"live": {
                     "MigratedEntry": {"transform": null},
                     "Entry": {"transform": null}
                 }}}}}
            ]
        }),
    );
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());

    suites.write(
        "desk/vectors/views_and_migrations.json",
        &json!({
            "case_id": "views-and-migrations",
            "vectors": [
                {"name": "no work", "kind": "no_op", "stages": {"build": {"schema": {"live": []}, "documents": {"rows": []}}}},
                {"name": "valid", "kind": "valid", "stages": {"build": {
                    "schema": {"live": base_schema},
                    "views": valid_views,
                    "migrations": valid_migrations,
                    "documents": valid_rows
                }}},
                {"name": "empty rows canary", "kind": "canary", "base": "valid",
                 "fails": ["build/captured_rows_count"],
                 "stages": {"build": {"documents": {"rows": []}}}},
                {"name": "dangling overlays", "kind": "canary", "base": "valid",
                 "fails": ["build/schema_matches"],
                 "stages": {"build": {
                     "absent": ["live"],
                     "views": valid_views,
                     "migrations": valid_migrations
                 }}}
            ]
        }),
    );
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Vector,
            "views names live, which is not given under schema"
        ),
        "{}",
        report.render()
    );
    assert!(
        mentions(
            &report,
            Area::Vector,
            "migrations names live, which is not given under schema"
        ),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn a_stale_staged_manifest_fails_unless_the_case_grades_its_repair() {
    let suites = Suites::new();
    let unmoved = json!([{"path": "packs/handbook/README.md", "exists": true}]);
    let mut retired_field = handbook_manifest(json!(HANDBOOK_ASSETS));
    retired_field["kind"] = json!("skills");
    suites.suite(
        "desk",
        &[(
            "install_handbook",
            install_case(retired_field, unmoved.clone()),
        )],
    );
    let report = suites.verify().await;
    assert!(
        mentions(&report, Area::StagedFixture, "is not a pack manifest"),
        "{}",
        report.render()
    );

    let misnamed_asset = || {
        handbook_manifest(json!([
            "README.md",
            "pack_config.json",
            "skills/radios/SKILL.md"
        ]))
    };
    suites.suite(
        "desk",
        &[("install_handbook", install_case(misnamed_asset(), unmoved))],
    );
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::StagedFixture,
            "declares the asset skills/radios/SKILL.md, which the case does not stage"
        ),
        "{}",
        report.render()
    );

    suites.suite(
        "desk",
        &[(
            "install_handbook",
            install_case(
                misnamed_asset(),
                json!([{"path": "packs/handbook/manifest.json", "pointer": "/assets",
                    "contains": "skills/radio/SKILL.md"}]),
            ),
        )],
    );
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());
    let repaired: Vec<&str> = report
        .repair_targets
        .iter()
        .map(|target| target.at.as_str())
        .collect();
    assert_eq!(
        repaired,
        [
            "desk/cases/install_handbook.json fixture packs/handbook/manifest.json",
            "desk/cases/install_handbook.json fixture packs/handbook/pack_config.json"
        ]
    );
}

#[nuclei::test]
async fn a_staged_configuration_the_loader_refuses_and_a_malformed_pointer_fail() {
    let suites = Suites::new();
    let mut case = install_case(
        handbook_manifest(json!(HANDBOOK_ASSETS)),
        json!([{"path": "packs/handbook/README.md", "pointer": "assets",
            "contains": "skills/radio/SKILL.md"}]),
    );
    case["fixtures"]["files"][1]["contents"] =
        json!(json!({"skills": [{"skill_id": "radio", "title": "Radio"}]}).to_string());
    suites.suite("desk", &[("install_handbook", case)]);
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::StagedFixture,
            "does not load as its pack's configuration"
        ),
        "{}",
        report.render()
    );
    assert!(
        mentions(&report, Area::Definition, "pointer"),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn capture_filters_reject_unknown_canonical_fields_and_accept_valid_graphql_filters() {
    let suites = Suites::new();
    suites.suite(
        "desk",
        &[(
            "bad_filter",
            json!({
                "case_id": "bad-filter", "split": "train",
                "stages": [{
                    "stage_id": "check", "prompt": "Check receipts.",
                    "capture": [
                        {"kind": "documents", "name": "receipts", "collection": "SourceReceipt",
                         "filter": {"node_did": {"_eq": "$trial"}},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "nested_top", "collection": "SourceReceipt",
                         "filter": {"_and": [{"_or": [{"missing_top": {"_eq": "x"}}]}]},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "nested_relation", "collection": "SourceReceipt",
                         "filter": {"_not": {"node": {"missing_on_node": {"_eq": "y"}}}},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "bad_op", "collection": "SourceReceipt",
                         "filter": {"phase": {"_eqq": "build"}},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "bad_not", "collection": "SourceReceipt",
                         "filter": {"_not": [{"phase": {"_eq": "build"}}]},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "bad_capture_ref", "collection": "SourceReceipt",
                         "filter": {"requester_did": {"_eq": {"$capture": null}}},
                         "fields": ["outcome"]},
                        {"kind": "documents", "name": "bad_ident", "collection": "SourceReceipt",
                         "filter": {"phase ": {"_eq": "build"}},
                         "fields": ["outcome"]}
                    ],
                    "checks": [{"check": "captured_rows_count", "tier": "acceptance",
                        "params": {"name": "receipts", "min": 1}}]
                }]
            }),
        )],
    );
    let report = suites.verify().await;
    for (capture, expected_parts) in [
        ("receipts", vec!["SourceReceipt", "node_did"]),
        ("nested_top", vec!["SourceReceipt", "missing_top"]),
        ("nested_relation", vec!["node", "missing_on_node"]),
        ("bad_op", vec!["SourceReceipt", "_eqq"]),
        ("bad_not", vec!["SourceReceipt", "_not"]),
        ("bad_capture_ref", vec!["SourceReceipt"]),
        ("bad_ident", vec!["SourceReceipt", "phase "]),
    ] {
        let prefix = format!("stage check capture {capture}: invalid SourceReceipt filter:");
        assert!(
            details(&report, Area::Definition).iter().any(|detail| {
                detail.contains(&prefix) && expected_parts.iter().all(|part| detail.contains(part))
            }),
            "expected {prefix} containing {expected_parts:?} in:\n{}",
            report.render()
        );
    }

    let valid = Suites::new();
    valid.suite(
        "desk",
        &[(
            "valid_filters",
            json!({
                "case_id": "valid-filters", "split": "train",
                "stages": [{
                    "stage_id": "check", "prompt": "Check receipts.",
                    "capture": [
                        {"kind": "documents", "name": "custom_rows", "collection": "CustomAppRow",
                         "filter": {"anything": {"_eq": "ignored_for_non_canonical"}},
                         "fields": ["anything"]},
                        {"kind": "documents", "name": "agents", "collection": "Agent",
                         "filter": {"node_did": {"_eq": "$trial"}},
                         "fields": ["display_name", "agent_did"]},
                        {"kind": "documents", "name": "receipts", "collection": "SourceReceipt",
                         "filter": {
                             "_and": [
                                 {"_docID": {"_ne": ""}},
                                 {"_workspaceID": {"_eq": "bae-1"}},
                                 {"_version": {"cid": {"_ne": ""}}},
                                 {"phase": {"_in": ["build", "install"]}},
                                 {"_or": [
                                     {"outcome": {"_ilike": "%ok%"}},
                                     {"_not": {"outcome": {"_eq": "failed"}}}
                                 ]},
                                 {"node": {"node_did": {"_eq": "$trial"}}},
                                 {"workspace": {"_and": [
                                     {"workspace_id": {"_eq": "lens"}},
                                     {"display_name": {"_ilike": "%lens%"}}
                                 ]}},
                                 {"requester_did": {"_eq": {"$capture": {
                                     "capture": "agents",
                                     "source_match": {"field": "display_name", "equals": "Helper"},
                                     "field": "agent_did"
                                 }}}}
                             ]
                         },
                         "fields": ["_workspaceID", "outcome"]}
                    ],
                    "checks": [{"check": "captured_rows_count", "tier": "acceptance",
                        "params": {"name": "receipts", "min": 1}}]
                }]
            }),
        )],
    );
    let report = valid.verify().await;
    assert!(report.passed(), "{}", report.render());
}
