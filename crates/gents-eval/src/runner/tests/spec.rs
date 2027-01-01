use super::*;
use crate::runner::spec::{fixtures, stage_specs};

#[test]
fn fixtures_merge_the_case_after_the_definition_and_read_assets_from_the_pack() {
    let pack = tempfile::tempdir().unwrap();
    std::fs::write(pack.path().join("seed.json"), b"{}").unwrap();
    let shared = EvalFixtures {
        assets: vec!["seed.json".into()],
        documents: Vec::new(),
        files: Vec::new(),
        schemas: vec!["type A {}".into()],
        seed_schemas: vec!["type SeedA { value: String }".into()],
    };
    let per_case = EvalFixtures {
        assets: Vec::new(),
        documents: vec![EvalFixtureDocument {
            collection: "A".into(),
            document: json!({"id": 1}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        }],
        files: vec![EvalFixtureFile {
            path: "inventory/edge-07.json".into(),
            contents: "{\"disk\": \"84%\"}\n".into(),
        }],
        schemas: vec!["type B {}".into()],
        seed_schemas: vec!["type SeedB { value: String }".into()],
    };

    let merged = fixtures(pack.path(), Some(&shared), Some(&per_case)).unwrap();
    assert_eq!(merged.schemas, ["type A {}", "type B {}"]);
    assert_eq!(
        merged.seed_schemas,
        [
            "type SeedA { value: String }",
            "type SeedB { value: String }"
        ]
    );
    assert_eq!(merged.documents.len(), 1);
    assert_eq!(
        merged.files,
        [
            FixtureFile {
                path: "seed.json".into(),
                contents: b"{}".to_vec(),
            },
            FixtureFile {
                path: "inventory/edge-07.json".into(),
                contents: b"{\"disk\": \"84%\"}\n".to_vec(),
            },
        ]
    );

    let escaping = EvalFixtures {
        assets: vec!["../outside.json".into()],
        ..EvalFixtures::default()
    };
    let error = fixtures(pack.path(), Some(&escaping), None).unwrap_err();
    assert!(
        format!("{error:#}").contains("inside the pack"),
        "{error:#}"
    );

    let absent = EvalFixtures {
        assets: vec!["gone.json".into()],
        ..EvalFixtures::default()
    };
    assert!(
        fixtures(pack.path(), Some(&absent), None).is_err(),
        "a missing asset is the runner's failure, not a trial outcome"
    );
}

#[test]
fn a_directory_asset_materializes_every_file_under_it() {
    let pack = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(pack.path().join("brief/notes")).unwrap();
    std::fs::write(pack.path().join("brief/kickoff.md"), b"k").unwrap();
    std::fs::write(pack.path().join("brief/notes/spec.json"), b"{}").unwrap();
    std::fs::write(pack.path().join("other.md"), b"o").unwrap();
    let declared = EvalFixtures {
        assets: vec!["brief".into()],
        ..EvalFixtures::default()
    };
    let merged = fixtures(pack.path(), Some(&declared), None).unwrap();
    assert_eq!(
        merged.files,
        [
            FixtureFile {
                path: "brief/kickoff.md".into(),
                contents: b"k".to_vec(),
            },
            FixtureFile {
                path: "brief/notes/spec.json".into(),
                contents: b"{}".to_vec(),
            },
        ]
    );
}

#[test]
fn a_stage_captures_what_it_declares_and_otherwise_what_the_run_requested() {
    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "k",
        "split": "train",
        "stages": [
            {
                "stage_id": "declared",
                "prompt": "p",
                "deadline_secs": 60,
                "capture": [
                    {
                        "kind": "documents",
                        "name": "items",
                        "collection": "AgentSession",
                        "filter": {"requester_did": {"_eq": "$trial"}},
                        "fields": ["title", "status"]
                    },
                    {"kind": "file", "name": "notes", "glob": "**/*.txt"}
                ]
            },
            {"stage_id": "bare", "prompt": "p"},
            {
                "stage_id": "seeded",
                "seed": {"collection": "Event", "document": {"kind": "signup"}},
                "deadline_secs": 60
            }
        ]
    }))
    .unwrap();
    let fallback = vec![Capture::Documents {
        name: "rows".into(),
        collection: "Row".into(),
        filter: json!({}),
        fields: Vec::new(),
        signer: false,
        signed_by: None,
        node: None,
    }];

    let stages = stage_specs(&case, &fallback);

    assert_eq!(
        (stages[0].stage_id.as_str(), stages[0].deadline_secs),
        ("declared", Some(60))
    );
    assert_eq!(stages[1].deadline_secs, None);
    assert_eq!(
        stages[0].captures,
        vec![
            Capture::Documents {
                name: "items".into(),
                collection: "AgentSession".into(),
                filter: json!({"requester_did": {"_eq": "$trial"}}),
                fields: vec!["title".into(), "status".into()],
                signer: false,
                signed_by: None,
                node: None,
            },
            Capture::File {
                name: "notes".into(),
                glob: "**/*.txt".into(),
                text_paths: Default::default(),
                node: None,
            },
        ]
    );
    assert_eq!(stages[1].captures, fallback);
    assert_eq!(stages[0].seed, None);
    assert_eq!(
        stages[2].seed,
        Some(FixtureDocument {
            collection: "Event".into(),
            document: json!({"kind": "signup"}),
            session_readers: Vec::new(),
            session_agent_owned: false,
            expired_client_request: false,
            node: None,
        })
    );
}

#[test]
fn a_file_capture_keeps_text_only_for_the_paths_its_stage_checks_read() {
    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "k",
        "split": "train",
        "stages": [
            {
                "stage_id": "edit",
                "prompt": "p",
                "capture": [
                    {"kind": "file", "name": "workspace", "glob": "**/*"},
                    {"kind": "file", "name": "logs", "glob": "logs/*"}
                ],
                "checks": [{
                    "check": "captured_files_match",
                    "tier": "acceptance",
                    "params": {"name": "workspace", "expect": [
                        {"path": "config/app.toml", "contains": "port"},
                        {"path": "run/status.json", "pointer": "/state", "equals": "up"},
                        {"path": "seed/input.csv", "equals": "id\n"},
                        {"path": "seed/schema.json", "sha256": "0".repeat(64)},
                        {"path": "run/server.lock", "exists": false}
                    ]}
                }, {
                    "check": "captured_rows_count",
                    "tier": "acceptance",
                    "params": {"name": "logs", "min": 1}
                }]
            },
            {
                "stage_id": "fallback",
                "prompt": "p",
                "checks": [{
                    "check": "captured_files_match",
                    "tier": "acceptance",
                    "params": {"name": "notes", "expect": [{"path": "a.txt", "matches": "^a"}]}
                }]
            }
        ]
    }))
    .unwrap();
    let fallback = vec![Capture::File {
        name: "notes".into(),
        glob: "*.txt".into(),
        text_paths: Default::default(),
        node: None,
    }];

    let stages = stage_specs(&case, &fallback);

    let text_paths = |stage: &StageSpec| -> Vec<(String, Vec<String>)> {
        stage
            .captures
            .iter()
            .filter_map(|capture| match capture {
                Capture::File {
                    name, text_paths, ..
                } => Some((name.clone(), text_paths.iter().cloned().collect())),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        text_paths(&stages[0]),
        [
            (
                "workspace".to_owned(),
                vec![
                    "config/app.toml".to_owned(),
                    "run/status.json".to_owned(),
                    "seed/input.csv".to_owned()
                ]
            ),
            ("logs".to_owned(), vec![])
        ],
        "exists and sha256 read no text, and an unread capture keeps none"
    );
    assert_eq!(
        text_paths(&stages[1]),
        [("notes".to_owned(), vec!["a.txt".to_owned()])]
    );
    assert_eq!(
        fallback,
        vec![Capture::File {
            name: "notes".into(),
            glob: "*.txt".into(),
            text_paths: Default::default(),
            node: None,
        }],
        "the run's own captures are not changed"
    );
}

#[test]
fn a_capture_spec_carries_signer_opt_ins_and_omits_them_when_unset() {
    let older = json!({"kind": "documents", "name": "rows", "collection": "Part",
        "filter": {}, "fields": ["sku"]});
    let opted = json!({"kind": "documents", "name": "rows", "collection": "Part",
        "filter": {}, "fields": ["sku"], "signer": true,
        "signed_by": {"$capture": {"capture": "agents",
            "source_match": {"field": "display_name", "equals": "Helper"},
            "field": "agent_did"}}});
    for authored in [older, opted] {
        let declared: gents_documents::EvalCapture =
            serde_json::from_value(authored.clone()).unwrap();
        let capture = Capture::from(&declared);
        assert_eq!(serde_json::to_value(&capture).unwrap(), authored);
        assert_eq!(
            serde_json::from_value::<Capture>(authored).unwrap(),
            capture
        );
    }
}

#[test]
fn a_cases_node_targets_reach_its_stages_captures_and_fixtures() {
    let case: EvalCase = serde_json::from_value(json!({
        "case_id": "peered",
        "split": "train",
        "nodes": 2,
        "fixtures": {
            "documents": [
                {"collection": "Part", "document": {"sku": "everywhere"}},
                {"collection": "Part", "document": {"sku": "first"}, "node": 0},
                {"collection": "Part", "document": {"sku": "second"}, "node": 1}
            ],
            "files": [{"path": "notes.md", "contents": "shared"}]
        },
        "stages": [
            {"stage_id": "write", "prompt": "p", "node": 1, "capture": [
                {"kind": "documents", "name": "rows", "collection": "Part", "filter": {}, "node": 0},
                {"kind": "runs", "name": "fired"}
            ]},
            {"stage_id": "read", "prompt": "p"}
        ]
    }))
    .unwrap();
    let stages = stage_specs(&case, &[]);
    assert_eq!(
        stages.iter().map(|stage| stage.node).collect::<Vec<_>>(),
        [Some(NodeTarget::Index(1)), None]
    );
    assert_eq!(
        stages[0]
            .captures
            .iter()
            .map(Capture::node)
            .collect::<Vec<_>>(),
        [Some(NodeTarget::Index(0)), None]
    );

    let merged = fixtures(Path::new("."), None, case.fixtures.as_ref()).unwrap();
    let held = |index| {
        let node = merged.for_node(index);
        let skus: Vec<String> = node
            .documents
            .iter()
            .map(|document| document.document["sku"].as_str().unwrap().to_owned())
            .collect();
        (skus, node.files.len())
    };
    assert_eq!(
        held(0),
        (vec!["everywhere".to_owned(), "first".to_owned()], 1)
    );
    assert_eq!(
        held(1),
        (vec!["everywhere".to_owned(), "second".to_owned()], 0)
    );
}
