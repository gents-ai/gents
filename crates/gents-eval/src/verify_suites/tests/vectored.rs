use serde_json::json;

use super::{dock_case, dock_vectors, mentions, Suites};
use crate::checks::CheckRegistry;
use crate::verify_suites::{load, vectors, Area, Problems, VerifySuitesError, VerifySuitesOptions};

#[nuclei::test]
async fn a_suite_manifest_selects_the_config_its_case_files_are_read_from() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    let path = suites.dir().join("desk/manifest.json");
    let mut manifest: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    manifest["config"] = json!("other_config.json");
    manifest["assets"]
        .as_array_mut()
        .unwrap()
        .push(json!("other_config.json"));
    suites.write("desk/manifest.json", &manifest);
    std::fs::copy(
        suites.dir().join("desk/pack_config.json"),
        suites.dir().join("desk/other_config.json"),
    )
    .unwrap();
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Definition,
            "a suite's manifest selects pack_config.json as its config"
        ),
        "{}",
        report.render()
    );
    assert_eq!(report.suites[0].cases, 0, "{}", report.render());
}

#[nuclei::test]
async fn a_loaded_case_with_no_case_file_is_a_problem_the_ratchet_does_not_skip() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    let config: serde_json::Value =
        serde_json::from_slice(&std::fs::read(suites.dir().join("desk/pack_config.json")).unwrap())
            .unwrap();
    let mut definition = config["eval_definitions"][0].clone();
    definition["node_did"] = json!("did:key:eval-owner");
    definition["cases"] = json!([dock_case()]);
    let loaded = load::Loaded {
        definition: serde_json::from_value(definition).unwrap(),
        case_files: Default::default(),
    };
    let suite = load::Suite {
        id: Some("desk".into()),
        dir: suites.dir().join("desk"),
        path: "desk".into(),
        unvectored_cases: 0,
        subject_fixtures: Vec::new(),
        loaded: None,
        problems: Problems::default(),
    };
    let dirs = vectors::Dirs {
        suites: suites.dir(),
        vectors: suites.dir().join("desk/vectors"),
    };
    let mut problems = Problems::default();
    let replayed = vectors::check(
        &suite,
        &loaded,
        &dirs,
        &CheckRegistry::builtin(),
        &mut vectors::Scratch::default(),
        &mut problems,
    )
    .await
    .unwrap();
    assert_eq!(replayed.cases, 0);
    let details: Vec<&str> = problems
        .0
        .iter()
        .map(|problem| problem.detail.as_str())
        .collect();
    assert_eq!(
        details,
        ["case dock-code is in the loaded definition but is none of the case files pack_config.json lists, so no vector file mirrors it"]
    );
}

#[nuclei::test]
async fn unvectored_cases_is_exactly_the_number_of_cases_without_a_vector_file() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.unvectored("desk", 0);
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Vector,
            "1 cases have no vector file and unvectored_cases allows 0; write vectors for [\"dock_code.json\"]"
        ),
        "{}",
        report.render()
    );

    suites.unvectored("desk", 1);
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());

    suites.write("desk/vectors/dock_code.json", &dock_vectors());
    let report = suites.verify().await;
    assert!(
        mentions(&report, Area::Vector, "ratchet unvectored_cases down to 0"),
        "{}",
        report.render()
    );

    suites.unvectored("desk", 0);
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());
}

#[nuclei::test]
async fn a_vectors_directory_that_does_not_exist_is_refused() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    let refused = suites
        .verify_with(VerifySuitesOptions {
            vectors_dir: Some(suites.dir().join("no-such-vectors")),
            ..VerifySuitesOptions::default()
        })
        .await;
    assert!(
        matches!(refused, Err(VerifySuitesError::VectorsDir(_))),
        "{refused:?}"
    );
}

#[nuclei::test]
async fn verifying_every_suite_finds_the_vectors_of_a_removed_suite_in_an_external_directory() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.unvectored("desk", 0);
    let external = Suites::new();
    external.write("desk/dock_code.json", &dock_vectors());
    external.write("retired/old_case.json", &dock_vectors());
    std::fs::write(external.dir().join("retired/README.md"), "# Retired\n").unwrap();
    let options = |suite: Option<&str>| VerifySuitesOptions {
        suite: suite.map(str::to_owned),
        vectors_dir: Some(external.dir().to_owned()),
        ..VerifySuitesOptions::default()
    };

    let report = suites.verify_with(options(None)).await.unwrap();
    let orphans: Vec<&str> = report
        .problems
        .iter()
        .filter(|problem| problem.detail.contains("mirrors no case"))
        .map(|problem| problem.at.as_str())
        .collect();
    let retired = external.dir().join("retired/old_case.json");
    assert_eq!(orphans, [retired.to_str().unwrap()], "{}", report.render());
    assert_eq!(report.problems.len(), 1, "{}", report.render());
    assert_eq!(report.suites[0].vectors, 3);

    let report = suites.verify_with(options(Some("desk"))).await.unwrap();
    assert!(report.passed(), "{}", report.render());
}

#[nuclei::test]
async fn hidden_entries_and_files_that_are_not_json_are_no_vectors() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.unvectored("desk", 0);
    suites.write("desk/vectors/dock_code.json", &dock_vectors());
    suites.write("desk/vectors/.cache/stale.json", &json!({}));
    for (name, contents) in [(".DS_Store", "\u{0}"), ("README.md", "# Vectors\n")] {
        std::fs::write(suites.dir().join("desk/vectors").join(name), contents).unwrap();
    }
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());

    let external = Suites::new();
    external.write("desk/dock_code.json", &dock_vectors());
    external.write(".git/desk/dock_code.json", &json!({}));
    std::fs::write(external.dir().join("README.md"), "# Vectors\n").unwrap();
    let report = suites
        .verify_with(VerifySuitesOptions {
            vectors_dir: Some(external.dir().to_owned()),
            ..VerifySuitesOptions::default()
        })
        .await
        .unwrap();
    assert!(report.passed(), "{}", report.render());
}
