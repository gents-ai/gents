use serde_json::{json, Value};

use std::path::Path;

use super::{handbook_manifest, install_case, mentions, Suites, HANDBOOK_ASSETS};
use crate::verify_suites::{Area, SubjectFiles, VerifySuitesOptions, VerifySuitesReport};

const REFUSED_PLUGIN: &str = "declares a plugin the pack builder refuses";

fn retired_manifest() -> Value {
    let mut manifest = handbook_manifest(json!(HANDBOOK_ASSETS));
    manifest["kind"] = json!("skills");
    manifest
}

fn graded(mut case: Value, check: Value) -> Value {
    case["stages"][0]["checks"] = json!([check]);
    case
}

fn files_check(expect: Value) -> Value {
    json!({"check": "captured_files_match", "tier": "acceptance",
        "params": {"name": "packs", "expect": expect}})
}

async fn verified(case: Value) -> VerifySuitesReport {
    let suites = Suites::new();
    suites.suite("desk", &[("install_handbook", case)]);
    suites.verify().await
}

fn staged(report: &VerifySuitesReport, text: &str) -> bool {
    mentions(report, Area::StagedFixture, text)
}

#[nuclei::test]
async fn a_pack_staged_through_fixture_assets_is_held_to_the_loader() {
    let suites = Suites::new();
    let mut case = install_case(
        json!({}),
        json!([{"path": "packs/handbook/README.md", "exists": true}]),
    );
    case["fixtures"] = json!({"assets": ["packs"]});
    suites.suite("desk", &[("install_handbook", case.clone())]);
    let report = suites.verify().await;
    assert!(
        staged(&report, "a trial cannot stage its fixtures"),
        "{}",
        report.render()
    );

    suites.write("desk/packs/handbook/manifest.json", &retired_manifest());
    std::fs::write(
        suites.dir().join("desk/packs/handbook/README.md"),
        "# Handbook\n",
    )
    .unwrap();
    let report = suites.verify().await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "{}",
        report.render()
    );
    assert_eq!(report.suites[0].staged_packs, 1);

    let mut current = handbook_manifest(json!(["README.md"]));
    current.as_object_mut().unwrap().remove("config");
    case["fixtures"]["files"] = json!([{
        "path": "packs/handbook/manifest.json", "contents": current.to_string()
    }]);
    suites.suite("desk", &[("install_handbook", case)]);
    let report = suites.verify().await;
    assert!(
        !staged(&report, "pack manifest"),
        "a case's own file replaces the asset at its path: {}",
        report.render()
    );
}

#[nuclei::test]
async fn only_a_weighted_expectation_of_the_refused_file_makes_it_a_repair_target() {
    let stale_readme = json!([{"path": "packs/handbook/README.md", "contains": "Second edition"}]);
    let report = verified(install_case(retired_manifest(), stale_readme.clone())).await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "{}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let mut at_root = install_case(
        retired_manifest(),
        json!([{"path": "README.md", "contains": "Second edition"}]),
    );
    for file in at_root["fixtures"]["files"].as_array_mut().unwrap() {
        let path = file["path"]
            .as_str()
            .unwrap()
            .replace("packs/handbook/", "");
        file["path"] = json!(path);
    }
    let report = verified(at_root).await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "{}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let repairs = json!([{"path": "packs/handbook/manifest.json", "contains": "second-edition"}]);
    let mut unweighted = files_check(repairs.clone());
    unweighted["weight"] = json!(0);
    let report = verified(graded(
        install_case(retired_manifest(), stale_readme.clone()),
        unweighted,
    ))
    .await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "a check of no weight grades nothing: {}",
        report.render()
    );

    let mut development = files_check(repairs.clone());
    development["tier"] = json!("development");
    let report = verified(graded(
        install_case(retired_manifest(), stale_readme.clone()),
        development,
    ))
    .await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "a development check grades nothing: {}",
        report.render()
    );

    let report = verified(install_case(retired_manifest(), repairs)).await;
    assert!(!staged(&report, "pack manifest"), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_text_file_read_through_a_pointer_fails_unless_the_case_grades_its_rewrite() {
    let case = |expect: Value| {
        let mut case = install_case(handbook_manifest(json!(HANDBOOK_ASSETS)), expect);
        case["fixtures"]["files"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path": "notes/rota.json", "contents": "monday: pier seven\n"}));
        case
    };
    let pointer = json!({"path": "notes/rota.json", "pointer": "/monday", "equals": "pier seven"});
    let report = verified(case(json!([pointer]))).await;
    assert!(
        staged(&report, "is read through a JSON pointer by captured_files_match but is staged as text that is not JSON"),
        "{}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let report = verified(case(json!([
        pointer,
        {"path": "notes/rota.json", "matches": "^\\{"}
    ])))
    .await;
    assert!(!staged(&report, "JSON pointer"), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_staged_pack_config_is_decoded_whatever_its_manifest_selects() {
    let unmoved = json!([{"path": "packs/handbook/README.md", "exists": true}]);
    let broken_config = |manifest: Value| {
        let mut case = install_case(manifest, unmoved.clone());
        case["fixtures"]["files"][1]["contents"] =
            json!(json!({"skills": [{"skill_id": "radio", "title": "Radio"}]}).to_string());
        case
    };

    let mut omits = handbook_manifest(json!(["README.md"]));
    omits.as_object_mut().unwrap().remove("config");
    let report = verified(broken_config(omits)).await;
    assert!(
        staged(&report, "is not a pack configuration"),
        "{}",
        report.render()
    );
    assert!(!staged(&report, "pack manifest"), "{}", report.render());

    let report = verified(broken_config(retired_manifest())).await;
    for text in ["is not a pack manifest", "is not a pack configuration"] {
        assert!(staged(&report, text), "{text}: {}", report.render());
    }

    let repairs_manifest =
        json!([{"path": "packs/handbook/manifest.json", "contains": "second-edition"}]);
    let mut case = broken_config(retired_manifest());
    case["stages"][0]["checks"][0]["params"]["expect"] = repairs_manifest;
    let report = verified(case).await;
    assert!(
        staged(&report, "is not a pack configuration"),
        "{}",
        report.render()
    );
    assert!(!staged(&report, "pack manifest"), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_staged_plugin_holds_what_the_pack_builder_reads() {
    let case = |source: Option<&str>, extra: &[&str]| {
        let mut plugin = json!({
            "name": "format_check", "description": "Checks formatting",
            "artifact": "plugins/format_check.afb", "language": "rust",
            "input_schema": {"type": "object", "properties": {}}
        });
        if let Some(source) = source {
            plugin["source"] = json!(source);
        }
        let mut assets: Vec<&str> = HANDBOOK_ASSETS.to_vec();
        assets.push("plugins/format_check.afb");
        let mut manifest = handbook_manifest(json!(assets));
        manifest["plugins"] = json!([plugin]);
        let mut case = install_case(
            manifest,
            json!([{"path": "packs/handbook/README.md", "exists": true}]),
        );
        let files = case["fixtures"]["files"].as_array_mut().unwrap();
        for path in extra {
            files.push(
                json!({"path": format!("packs/handbook/{path}"), "contents": "fn main() {}\n"}),
            );
        }
        case
    };

    let report = verified(case(None, &[])).await;
    assert!(
        staged(
            &report,
            "has no source and its artifact is missing: plugins/format_check.afb"
        ),
        "{}",
        report.render()
    );

    let report = verified(case(None, &["plugins/format_check.afb"])).await;
    assert!(!staged(&report, REFUSED_PLUGIN), "{}", report.render());

    let report = verified(case(Some("plugin_src"), &["plugin_src/main.rs"])).await;
    assert!(
        staged(&report, "has no source/main.rs in plugin_src"),
        "{}",
        report.render()
    );

    let report = verified(case(Some("plugin_src"), &["plugin_src/source/main.rs"])).await;
    assert!(!staged(&report, REFUSED_PLUGIN), "{}", report.render());
    assert!(!staged(&report, "pack manifest"), "{}", report.render());
    assert!(
        !staged(&report, "declares the asset"),
        "{}",
        report.render()
    );
}

#[nuclei::test]
async fn an_expectation_the_staged_file_already_meets_grades_no_repair() {
    let present = json!([{"path": "packs/handbook/manifest.json", "exists": true}]);
    let report = verified(install_case(retired_manifest(), present)).await;
    assert!(
        staged(&report, "is not a pack manifest"),
        "a guard the malformed manifest already passes repairs nothing: {}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let absent = json!([{"path": "packs/handbook/manifest.json", "exists": false}]);
    let report = verified(install_case(retired_manifest(), absent)).await;
    assert!(!staged(&report, "pack manifest"), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn an_unstaged_asset_is_repaired_at_the_manifest_or_the_asset_never_at_the_config() {
    let misnamed = || {
        handbook_manifest(json!([
            "README.md",
            "pack_config.json",
            "skills/radio/SKILL.md",
            "skills/flares/SKILL.md"
        ]))
    };
    let unstaged = "declares the asset skills/flares/SKILL.md, which the case does not stage";

    let config = json!([{"path": "packs/handbook/pack_config.json", "contains": "flares"}]);
    let report = verified(install_case(misnamed(), config)).await;
    assert!(
        staged(&report, unstaged),
        "the pack's config is no part of a missing asset: {}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let asset = json!([{"path": "packs/handbook/skills/flares/SKILL.md", "exists": true}]);
    let report = verified(install_case(misnamed(), asset)).await;
    assert!(!staged(&report, unstaged), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_staged_pack_the_case_grades_the_installing_of_is_a_repair_target() {
    let installing = |coordinate: &str, version: &str, collection: &str, weight: u32| {
        let mut case = install_case(
            retired_manifest(),
            json!([{"path": "packs/handbook/manifest.json", "exists": true}]),
        );
        let stage = &mut case["stages"][0];
        stage["capture"].as_array_mut().unwrap().push(json!({
            "kind": "documents", "name": "install", "collection": collection,
            "filter": {"coordinate": {"_eq": coordinate}},
            "fields": ["coordinate", "version"]
        }));
        stage["checks"].as_array_mut().unwrap().push(json!({
            "check": "crew_spec_match", "tier": "acceptance", "weight": weight,
            "params": {"rows": [{"capture": "install", "key": "coordinate", "id": coordinate,
                "expect": [{"field": "version", "equals": version}]}]}
        }));
        case
    };

    let report = verified(installing(
        "fielddesk/handbook",
        "1.0.0",
        "PackInstallation",
        1,
    ))
    .await;
    assert!(!staged(&report, "pack manifest"), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());

    for (coordinate, version, collection, weight) in [
        ("fielddesk/handbook", "1.1.0", "PackInstallation", 1),
        ("fielddesk/almanac", "1.0.0", "PackInstallation", 1),
        ("fielddesk/handbook", "1.0.0", "Skill", 1),
        ("fielddesk/handbook", "1.0.0", "PackInstallation", 0),
    ] {
        let report = verified(installing(coordinate, version, collection, weight)).await;
        assert!(
            staged(&report, "is not a pack manifest"),
            "{coordinate} {version} {collection} weight {weight}: {}",
            report.render()
        );
        assert!(report.repair_targets.is_empty(), "{}", report.render());
    }
}

#[nuclei::test]
async fn a_plugin_refused_for_its_entry_file_is_repaired_at_that_file() {
    let case = |expect: Value| {
        let mut assets: Vec<&str> = HANDBOOK_ASSETS.to_vec();
        assets.push("plugins/format_check.afb");
        let mut manifest = handbook_manifest(json!(assets));
        manifest["plugins"] = json!([{
            "name": "format_check", "description": "Checks formatting",
            "artifact": "plugins/format_check.afb", "language": "rust",
            "source": "plugin_src",
            "input_schema": {"type": "object", "properties": {}}
        }]);
        let mut case = install_case(manifest, expect);
        case["fixtures"]["files"].as_array_mut().unwrap().push(
            json!({"path": "packs/handbook/plugin_src/main.rs", "contents": "fn main() {}\n"}),
        );
        case
    };

    let misplaced =
        json!([{"path": "packs/handbook/plugin_src/main.rs", "contains": "format_check"}]);
    let report = verified(case(misplaced)).await;
    assert!(
        staged(&report, "has no source/main.rs in plugin_src"),
        "{}",
        report.render()
    );
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let entry = json!([{"path": "packs/handbook/plugin_src/source/main.rs", "exists": true}]);
    let report = verified(case(entry)).await;
    assert!(!staged(&report, REFUSED_PLUGIN), "{}", report.render());
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_null_pointer_reads_the_whole_text_as_the_grader_reads_it() {
    let case = |expect: Value| {
        let mut case = install_case(handbook_manifest(json!(HANDBOOK_ASSETS)), expect);
        case["fixtures"]["files"]
            .as_array_mut()
            .unwrap()
            .push(json!({"path": "notes/rota.json", "contents": "monday: pier seven\n"}));
        case
    };
    let report = verified(case(json!([
        {"path": "notes/rota.json", "pointer": null, "contains": "pier seven"}
    ])))
    .await;
    assert!(!staged(&report, "JSON pointer"), "{}", report.render());
    assert!(report.repair_targets.is_empty(), "{}", report.render());

    let report = verified(case(json!([
        {"path": "notes/rota.json", "pointer": "/monday", "equals": "pier seven"},
        {"path": "notes/rota.json", "pointer": null, "matches": "^\\{"}
    ])))
    .await;
    assert!(
        !staged(&report, "JSON pointer"),
        "a null pointer is the whole text, whose rewrite the case grades: {}",
        report.render()
    );
    assert_eq!(report.repair_targets.len(), 1, "{}", report.render());
}

#[nuclei::test]
async fn a_fixture_asset_is_read_from_the_subject_a_trial_freezes() {
    let suites = Suites::new();
    let mut case = install_case(
        json!({}),
        json!([{"path": "packs/handbook/README.md", "exists": true}]),
    );
    case["fixtures"] = json!({"assets": ["packs"]});
    suites.suite("desk", &[("install_handbook", case)]);
    let mut current = handbook_manifest(json!(["README.md"]));
    current.as_object_mut().unwrap().remove("config");
    suites.write("desk/packs/handbook/manifest.json", &current);
    std::fs::write(
        suites.dir().join("desk/packs/handbook/README.md"),
        "# Handbook\n",
    )
    .unwrap();

    let verify = |subject: SubjectFiles| {
        let suites = &suites;
        async move {
            let layering = move |_: &Path| -> Result<SubjectFiles, String> { Ok(subject.clone()) };
            suites
                .verify_with(VerifySuitesOptions {
                    subject_layering: Some(&layering),
                    ..VerifySuitesOptions::default()
                })
                .await
                .unwrap()
        }
    };

    let report = verify(SubjectFiles::new()).await;
    assert!(
        staged(&report, "the subject the trial runs carries no such file"),
        "an asset beside suite.json alone reaches no trial: {}",
        report.render()
    );

    let carried = SubjectFiles::from([
        (
            "packs/handbook/manifest.json".to_owned(),
            current.to_string().into_bytes(),
        ),
        (
            "packs/handbook/README.md".to_owned(),
            b"# Handbook\n".to_vec(),
        ),
    ]);
    let report = verify(carried).await;
    assert!(
        !staged(&report, "a trial cannot stage its fixtures"),
        "{}",
        report.render()
    );
    assert_eq!(report.suites[0].staged_packs, 1);
}
