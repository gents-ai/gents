use super::contract_tests::{entry, goal};
use super::*;
use gents_lean_vocab::families::goal_request_assignment_contracts_history as history;
use gents_store::identity::KeyIdentity;
use rapidhash::RapidHashMap;
use serde_json::{json, Value};

fn assignment_value(value: &history::Version<String>) -> Value {
    json!({
        "goal": value.assignment.goal,
        "owner": value.assignment.owner,
        "root": value.assignment.root,
        "session": value.assignment.session,
    })
}

fn versions(
    values: &[history::Version<String>],
    identities: &[KeyIdentity],
) -> Vec<super::super::GoalAssignmentVersion> {
    values
        .iter()
        .map(|value| {
            let mut goal = goal(&assignment_value(value), identities);
            goal.doc_id = format!("goal-document-{}", value.document);
            goal.status = value.status.clone();
            super::super::GoalAssignmentVersion::from_snapshot(
                goal,
                format!("commit-{}", value.commit),
                value.height as i64,
                value
                    .parents
                    .iter()
                    .map(|id| format!("commit-{id}"))
                    .collect(),
            )
        })
        .collect()
}

fn entry_value(case: &history::HistoryCase<String>) -> Value {
    json!({
        "owner": case.entry.owner,
        "session": case.entry.session,
        "doc": case.entry.doc,
        "reference": case.entry.reference.as_ref().map(|reference| json!({
            "goal": reference.goal,
            "root": reference.root,
        })),
        "signature_valid": case.entry.signature_valid,
    })
}

fn observation(
    value: anyhow::Result<RequestAssignmentObservation>,
    roots: Option<&RapidHashMap<u64, String>>,
) -> history::ObservationWire<String> {
    match value {
        Ok(RequestAssignmentObservation::Assigned(goal)) => {
            let root = goal.assignment_root_request_doc_id.as_deref().unwrap();
            let root = roots
                .map(|roots| {
                    *roots
                        .iter()
                        .find(|(_, doc)| doc.as_str() == root)
                        .unwrap()
                        .0
                })
                .unwrap_or_else(|| {
                    root.strip_prefix("physical-")
                        .unwrap()
                        .parse::<u64>()
                        .unwrap()
                });
            history::ObservationWire {
                kind: "assigned".into(),
                goal: Some(
                    goal.goal_id
                        .strip_prefix("goal-")
                        .unwrap()
                        .parse::<u64>()
                        .unwrap(),
                ),
                root: Some(root),
                status: Some(goal.status.clone()),
            }
        }
        Ok(RequestAssignmentObservation::None) => history::ObservationWire {
            kind: "unassigned".into(),
            goal: None,
            root: None,
            status: None,
        },
        _ => history::ObservationWire {
            kind: "unknown".into(),
            goal: None,
            root: None,
            status: None,
        },
    }
}

#[nuclei::test]
async fn generated_assignment_histories_drive_goal_version_selection() {
    let temp = tempfile::tempdir().unwrap();
    let identities = [
        KeyIdentity::load_or_create(temp.path().join("one.key"), None).unwrap(),
        KeyIdentity::load_or_create(temp.path().join("two.key"), None).unwrap(),
    ];
    for case in
        gents_lean_vocab::families::goal_request_assignment_contracts_history::cases::<String>()
    {
        let entry = entry(&entry_value(&case.input), &identities).await;
        let actual = latest_assignment_goals(&versions(&case.input.versions, &identities))
            .map(|goals| observe_request_assignment(&goals, &entry));
        case.check(observation(actual, None));
    }
}
