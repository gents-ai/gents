use serde_json::json;

use super::{dock_case, mentions, Suites};
use crate::verify_suites::suite_file::{is_suite_id, SuiteFile, SUITE_FILE};
use crate::verify_suites::{Area, VerifySuitesError, MATRIX_FILE};

fn garbage(suites: &Suites, relative: &str) {
    let path = suites.dir().join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "{ not json").unwrap();
}

#[nuclei::test]
async fn one_suite_is_verified_without_the_problems_of_another() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.suite("pier", &[("dock_code", dock_case())]);
    suites.suite("quay", &[("dock_code", dock_case())]);
    suites.write(
        &format!("pier/{SUITE_FILE}"),
        &json!({"id": "pier", "title": "Pier", "coverage": [], "tier": "smoke"}),
    );
    garbage(&suites, "quay/pack_config.json");
    garbage(&suites, &format!("wharf/{SUITE_FILE}"));
    suites.write(MATRIX_FILE, &json!({"default": ["desk", "nowhere"]}));

    let report = suites.verify_suite("desk").await.unwrap();
    assert!(report.passed(), "{}", report.render());
    let verified: Vec<&str> = report
        .suites
        .iter()
        .map(|suite| suite.id.as_str())
        .collect();
    assert_eq!(verified, ["desk"]);

    let report = suites.verify().await;
    assert!(mentions(&report, Area::Suite, "unknown field `tier`"));
    assert!(
        report
            .problems
            .iter()
            .any(|problem| problem.area == Area::Definition && problem.at == "quay"),
        "{}",
        report.render()
    );
    assert!(mentions(&report, Area::Suite, "key must be a string"));
    assert!(mentions(
        &report,
        Area::Matrix,
        "default nowhere has no suite.json"
    ));
}

#[nuclei::test]
async fn a_suite_whose_own_file_does_not_load_reports_that_instead_of_being_unknown() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    suites.suite("pier", &[("dock_code", dock_case())]);
    suites.write(
        &format!("pier/{SUITE_FILE}"),
        &json!({"id": "pier", "title": "Pier", "coverage": [], "tier": "smoke"}),
    );
    let report = suites.verify_suite("pier").await.unwrap();
    assert!(
        mentions(&report, Area::Suite, "unknown field `tier`"),
        "{}",
        report.render()
    );
    assert_eq!(report.problems.len(), 1, "{}", report.render());

    garbage(&suites, &format!("pier/{SUITE_FILE}"));
    let report = suites.verify_suite("pier").await.unwrap();
    let [unreadable] = report.problems.as_slice() else {
        panic!("{}", report.render())
    };
    assert_eq!(
        (unreadable.area, unreadable.at.as_str()),
        (Area::Suite, "pier/suite.json")
    );
    let report = suites.verify_suite("desk").await.unwrap();
    assert!(report.passed(), "{}", report.render());

    suites.suite("pier", &[("dock_code", dock_case())]);
    let unknown = suites.verify_suite("wharf").await;
    assert!(
        matches!(unknown, Err(VerifySuitesError::UnknownSuite { .. })),
        "{unknown:?}"
    );
}

#[nuclei::test]
async fn a_hidden_directory_and_a_suites_own_directory_hold_no_other_suite() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    garbage(&suites, &format!(".stash/pier/{SUITE_FILE}"));
    garbage(&suites, &format!("group/.old/pier/{SUITE_FILE}"));
    garbage(&suites, &format!("desk/nested/{SUITE_FILE}"));
    let report = suites.verify().await;
    assert!(report.passed(), "{}", report.render());
    assert_eq!(report.suites.len(), 1);
}

#[nuclei::test]
async fn every_suite_is_verified_against_the_launchers_default_list_when_the_suites_hold_none() {
    let suites = Suites::new();
    suites.suite("desk", &[("dock_code", dock_case())]);
    std::fs::remove_file(suites.dir().join(MATRIX_FILE)).unwrap();
    let report = suites.verify().await;
    assert!(
        mentions(
            &report,
            Area::Matrix,
            "the suites hold no matrix.json, so this is the launcher's own default list"
        ),
        "{}",
        report.render()
    );
    let report = suites.verify_suite("desk").await.unwrap();
    assert!(report.passed(), "{}", report.render());
}

#[test]
fn a_suite_id_is_one_plain_path_component() {
    for id in ["desk", "agent-config", "v1.2_desk", "9lives"] {
        assert!(is_suite_id(id), "{id}");
    }
    for id in [
        "",
        ".",
        "..",
        "../desk",
        "a/b",
        "-desk",
        ".desk",
        "_desk",
        "a b",
        "a\\b",
        "d\u{e9}sk",
    ] {
        assert!(!is_suite_id(id), "{id:?}");
        let file: SuiteFile =
            serde_json::from_value(json!({"id": id, "title": "Desk", "coverage": []})).unwrap();
        assert!(
            file.problems()
                .iter()
                .any(|problem| problem.contains("is not a plain name")),
            "{id:?}"
        );
    }
    let ratcheted: SuiteFile = serde_json::from_value(
        json!({"id": "desk", "title": "Desk", "coverage": [], "unvectored_cases": 3}),
    )
    .unwrap();
    assert_eq!(ratcheted.unvectored_cases, 3);
    for refused in [json!(-1), json!(true), json!("3"), json!(1.5)] {
        let file =
            json!({"id": "desk", "title": "Desk", "coverage": [], "unvectored_cases": refused});
        assert!(
            serde_json::from_value::<SuiteFile>(file).is_err(),
            "{refused}"
        );
    }
}
