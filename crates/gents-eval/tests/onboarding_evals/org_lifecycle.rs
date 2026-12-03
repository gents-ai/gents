use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::Value;

use super::registry::{array, fixtures, json};

#[test]
fn every_lifecycle_stage_checks_the_complete_actor_document_matrix() {
    let suite = fixtures().join("org_lifecycle");
    let pack = json(&suite.join("pack_config.json"));
    let vectors =
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/onboarding_evals/vectors/org_lifecycle");
    let mut splits = BTreeMap::new();
    for entry in array(&pack["eval_definitions"][0]["cases"]) {
        let file = Path::new(entry.as_str().unwrap());
        let case = json(&suite.join(file));
        let examples = json(&vectors.join(file.file_name().unwrap()));
        let valid = array(&examples["vectors"])
            .find(|example| example["kind"] == "valid")
            .unwrap();
        *splits
            .entry(case["split"].as_str().unwrap().to_owned())
            .or_insert(0) += 1;
        let mut actors: BTreeSet<&str> = array(&case["fixtures"]["documents"])
            .filter(|row| row["collection"] == "CompanyMembership")
            .map(|row| row["document"]["actor"].as_str().unwrap())
            .collect();
        for stage in array(&case["stages"]) {
            let stage_id = stage["stage_id"].as_str().unwrap();
            let state = &valid["stages"][stage_id]["documents"];
            let members = &state["CompanyMembership"];
            actors.extend(array(members).map(|m| m["actor"].as_str().unwrap()));
            let mut expected = BTreeMap::new();
            for actor in &actors {
                for doc in array(&state["CompanyDocument"]) {
                    let slug = doc["slug"].as_str().unwrap();
                    let may_read = array(members).any(|member| {
                        member["actor"] == *actor
                            && array(&state["DocumentReader"]).any(|grant| {
                                grant["team"] == member["team"] && grant["slug"] == slug
                            })
                    });
                    expected.insert((*actor, slug), u64::from(may_read));
                }
            }
            assert_eq!(
                checked_pairs(stage),
                expected,
                "{} / {stage_id}",
                case["case_id"]
            );
        }
    }
    assert_eq!(
        splits,
        BTreeMap::from([
            ("held_out".into(), 3),
            ("train".into(), 6),
            ("validation".into(), 3)
        ])
    );
}

fn checked_pairs(stage: &Value) -> BTreeMap<(&str, &str), u64> {
    let counts = array(&stage["checks"])
        .filter(|check| check["check"] == "crew_spec_match" && check["tier"] == "acceptance")
        .flat_map(|check| array(&check["params"]["present"]))
        .map(|rule| (rule["capture"].as_str().unwrap(), rule))
        .collect::<BTreeMap<_, _>>();
    let mut pairs = BTreeMap::new();
    for cap in array(&stage["capture"]).filter(|c| c["collection"] == "ReadableDocument") {
        let Some(rule) = counts.get(cap["name"].as_str().unwrap()) else {
            continue;
        };
        let filter = &cap["filter"];
        if let (Some(actor), Some(slug)) = (
            filter["actor"]["_eq"].as_str(),
            filter["slug"]["_eq"].as_str(),
        ) {
            assert_eq!(filter.as_object().unwrap().len(), 2);
            assert_eq!(rule["min"], rule["max"]);
            assert!(pairs
                .insert((actor, slug), rule["min"].as_u64().unwrap())
                .is_none());
        }
    }
    pairs
}
