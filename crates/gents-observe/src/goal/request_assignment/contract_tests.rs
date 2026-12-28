use super::*;
use gents_lean_vocab::families::goal_request_assignment_contracts_signed_binding as signed_binding;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
};
use gents_protocol::request_input::GoalAssignmentInput;
use gents_store::identity::{KeyIdentity, NodeIdentity};
use serde_json::{json, Value};

#[nuclei::test]
async fn physical_goal_caller_reuses_the_signed_session_observation() {
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("node.key"), None).unwrap();
    let row = entry(
        &json!({"owner":1,"session":1,"doc":1,"reference":null,"signature_valid":true}),
        std::slice::from_ref(&identity),
    )
    .await;
    let assignments =
        request_assignments(identity.did(), "session-1", vec![row.clone()], vec![]).unwrap();
    let (observed, assignment) = assignments
        .observe_physical_request("physical-1", "request-1")
        .unwrap();
    assert_eq!(observed.doc_id, row.doc_id);
    assert!(matches!(assignment, RequestAssignmentObservation::None));
    assert!(assignments
        .observe_physical_request("physical-1", "other")
        .is_err());
    assert!(assignments
        .observe_physical_request("missing", "request-1")
        .is_err());
    assert!(
        request_assignments(identity.did(), "session-1", vec![row.clone(), row], vec![]).is_err()
    );
}

#[test]
fn task_goal_assignment_root_matches_lean() {
    gents_lean_vocab::families::trigger_delivery_assignment_root::replay(|input| {
        entry_matches_assignment(
            "goal",
            input.assigned.as_deref(),
            &AgentRequestRow {
                doc_id: input.observed.clone(),
                ..AgentRequestRow::default()
            },
        )
    });
}

pub(super) fn goal(value: &Value, identities: &[KeyIdentity]) -> GoalDocument {
    serde_json::from_value(json!({
        "_docID":format!("goal-doc-{}-{}",value["goal"],value["root"]),
        "goal_id":format!("goal-{}",value["goal"]),
        "node_did":identities[value["owner"].as_u64().unwrap() as usize - 1].did(),
        "session_id":format!("session-{}",value["session"]),
        "assignment_root_request_doc_id":value["root"].as_u64().map(|root|format!("physical-{root}")),
        "status":"active"
    })).unwrap()
}

pub(super) async fn entry(value: &Value, identities: &[KeyIdentity]) -> AgentRequestRow {
    let identity = &identities[value["owner"].as_u64().unwrap() as usize - 1];
    let mut request = AgentRequestCreate::base(
        RequestPurpose::Normal,
        format!("request-{}", value["doc"]),
        RequestScope::new(
            identity.did(),
            identity.did(),
            identity.did(),
            format!("session-{}", value["session"]),
        ),
        "follow up",
        "interactive",
        "2026-10-21T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    request.input.goal_assignment = value["reference"].as_object().map(|_| GoalAssignmentInput {
        goal_id: format!("goal-{}", value["reference"]["goal"]),
        root_request_doc_id: value["reference"]["root"]
            .as_u64()
            .map(|root| format!("physical-{root}")),
    });
    request.admission.signature = identity.sign(&request.signing_payload()).await.unwrap();
    let mut row = serde_json::to_value(&request).unwrap();
    row.as_object_mut().unwrap().remove("admission");
    row["_docID"] = json!(format!("physical-{}", value["doc"]));
    row["admission_kind"] = json!(request.admission.kind.as_str());
    row["admission_signer_did"] = json!(request.admission.signer_did);
    row["admission_signature"] = json!(bs58::encode(request.admission.signature).into_string());
    if value["signature_valid"] == false {
        row["content"] = json!("changed after signing");
    }
    serde_json::from_value(row).unwrap()
}

fn label(value: &str, prefix: &str) -> u64 {
    value.strip_prefix(prefix).unwrap().parse::<u64>().unwrap()
}

pub(super) fn queue_scope_wire(scope: RequestAssignmentScope) -> signed_binding::QueueScopeWire {
    match scope {
        RequestAssignmentScope::Unassigned => signed_binding::QueueScopeWire {
            kind: "unassigned".into(),
            entry: None,
            goal: None,
            root: None,
        },
        RequestAssignmentScope::Unresolved { entry_doc_id } => signed_binding::QueueScopeWire {
            kind: "unresolved".into(),
            entry: Some(label(&entry_doc_id, "physical-")),
            goal: None,
            root: None,
        },
        RequestAssignmentScope::Referenced(reference) => signed_binding::QueueScopeWire {
            kind: "referenced".into(),
            entry: None,
            goal: Some(label(&reference.goal_id, "goal-")),
            root: Some(label(
                reference.root_request_doc_id.as_deref().unwrap(),
                "physical-",
            )),
        },
    }
}

#[nuclei::test]
async fn generated_goal_request_assignments_drive_signed_binding() {
    let temp = tempfile::tempdir().unwrap();
    let identities = [
        KeyIdentity::load_or_create(temp.path().join("one.key"), None).unwrap(),
        KeyIdentity::load_or_create(temp.path().join("two.key"), None).unwrap(),
    ];
    for case in
        gents_lean_vocab::families::goal_request_assignment_contracts_signed_binding::cases()
    {
        let input = &case.input;
        let entry = entry(&serde_json::to_value(&input.entry).unwrap(), &identities).await;
        let assignment = goal(
            &serde_json::to_value(&input.assignment).unwrap(),
            &identities,
        );
        let member = request_belongs_to_goal(&assignment, &entry);
        if assignment.assignment_root_request_doc_id.is_some() {
            assert_eq!(
                super::super::request_head::latest_goal_request(
                    &assignment,
                    std::slice::from_ref(&entry)
                )
                .map(|row| row.doc_id.as_ref()),
                member.then_some(entry.doc_id.as_ref()),
                "{}: signed assignment head",
                input.name,
            );
        }
        let goals = input
            .observed
            .iter()
            .map(|value| goal(&serde_json::to_value(value).unwrap(), &identities))
            .collect::<Vec<_>>();
        let observation = observe_request_assignment(&goals, &entry);
        let queue_scope = request_assignment_scope(&entry, &observation)
            .ok()
            .map(queue_scope_wire);
        let observation = match observation {
            RequestAssignmentObservation::None => signed_binding::AssignmentObservationWire {
                kind: "unassigned".into(),
                goal: None,
                root: None,
            },
            RequestAssignmentObservation::Unknown => signed_binding::AssignmentObservationWire {
                kind: "unknown".into(),
                goal: None,
                root: None,
            },
            RequestAssignmentObservation::Assigned(goal) => {
                signed_binding::AssignmentObservationWire {
                    kind: "assigned".into(),
                    goal: Some(label(&goal.goal_id, "goal-")),
                    root: Some(label(
                        goal.assignment_root_request_doc_id.as_deref().unwrap(),
                        "physical-",
                    )),
                }
            }
        };
        case.check(signed_binding::SignedBindingOutput {
            member,
            observation,
            queue_scope,
        });
    }
}

async fn signed_retry_row(
    identity: &KeyIdentity,
    doc_id: &str,
    request_id: &str,
    purpose: RequestPurpose,
    state: gents_protocol::request_lifecycle::RequestLifecycleState,
    retry_parent: Option<(&str, &str)>,
    tamper: bool,
) -> AgentRequestRow {
    let mut request = AgentRequestCreate::base(
        purpose,
        request_id,
        RequestScope::new(identity.did(), identity.did(), identity.did(), "session-1"),
        "retry work",
        "interactive",
        "2026-10-21T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    if let Some((parent_request_id, parent_doc_id)) = retry_parent {
        request.retry_parent_request = Some(parent_request_id.to_owned());
        request.retry_parent_request_doc_id = Some(parent_doc_id.to_owned());
        request.retry_root_request = Some("req-0".to_owned());
        request.retry_count = 1;
    }
    request.admission.signature = identity.sign(&request.signing_payload()).await.unwrap();
    let mut row = serde_json::to_value(&request).unwrap();
    row.as_object_mut().unwrap().remove("admission");
    row["_docID"] = json!(doc_id);
    row["lifecycle_state"] = json!(state.as_str());
    row["admission_kind"] = json!(request.admission.kind.as_str());
    row["admission_signer_did"] = json!(request.admission.signer_did);
    row["admission_signature"] = json!(bs58::encode(request.admission.signature).into_string());
    if tamper {
        row["content"] = json!("tampered after signing");
    }
    serde_json::from_value(row).unwrap()
}

#[nuclei::test]
async fn active_retry_recovery_walks_verified_normal_retry_chains() {
    use gents_protocol::request_lifecycle::RequestLifecycleState as State;

    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("node.key"), None).unwrap();

    let r0 = signed_retry_row(
        &identity,
        "doc-0",
        "req-0",
        RequestPurpose::Normal,
        State::Failed,
        None,
        false,
    )
    .await;
    let r1_active = signed_retry_row(
        &identity,
        "doc-1",
        "req-1",
        RequestPurpose::Normal,
        State::Pending,
        Some(("req-0", "doc-0")),
        false,
    )
    .await;
    assert_eq!(
        active_retry_recovery(&r0, &[r0.clone(), r1_active.clone()])
            .map(|row| row.request_id.as_str()),
        Some("req-1"),
    );

    let r1_failed = signed_retry_row(
        &identity,
        "doc-1",
        "req-1",
        RequestPurpose::Normal,
        State::Failed,
        Some(("req-0", "doc-0")),
        false,
    )
    .await;
    let r2_active = signed_retry_row(
        &identity,
        "doc-2",
        "req-2",
        RequestPurpose::Normal,
        State::Processing,
        Some(("req-1", "doc-1")),
        false,
    )
    .await;
    assert_eq!(
        active_retry_recovery(&r0, &[r0.clone(), r1_failed.clone(), r2_active.clone()])
            .map(|row| row.request_id.as_str()),
        Some("req-2"),
    );

    let r1_aux = signed_retry_row(
        &identity,
        "doc-1",
        "req-1",
        RequestPurpose::TitleAudit,
        State::Pending,
        Some(("req-0", "doc-0")),
        false,
    )
    .await;
    assert!(active_retry_recovery(&r0, &[r0.clone(), r1_aux]).is_none());

    let r1_tampered = signed_retry_row(
        &identity,
        "doc-1",
        "req-1",
        RequestPurpose::Normal,
        State::Failed,
        Some(("req-0", "doc-0")),
        true,
    )
    .await;
    assert!(active_retry_recovery(&r0, &[r0.clone(), r1_tampered, r2_active.clone()]).is_none());

    let r2_fork = signed_retry_row(
        &identity,
        "doc-2b",
        "req-2b",
        RequestPurpose::Normal,
        State::Claimed,
        Some(("req-1", "doc-1")),
        false,
    )
    .await;
    assert!(
        active_retry_recovery(&r0, &[r0.clone(), r1_failed.clone(), r2_active, r2_fork]).is_none()
    );

    let r2_completed = signed_retry_row(
        &identity,
        "doc-2",
        "req-2",
        RequestPurpose::Normal,
        State::Completed,
        Some(("req-1", "doc-1")),
        false,
    )
    .await;
    assert!(active_retry_recovery(&r0, &[r0.clone(), r1_failed, r2_completed]).is_none());

    let mut cyclic_r0 = r0.clone();
    cyclic_r0.retry_parent_request_doc_id = Some("doc-1".into());
    let mut cyclic_r1 = signed_retry_row(
        &identity,
        "doc-1",
        "req-1",
        RequestPurpose::Normal,
        State::Failed,
        Some(("req-0", "doc-0")),
        false,
    )
    .await;
    cyclic_r1.retry_parent_request = Some("req-0".into());
    assert!(active_retry_recovery(&cyclic_r0, &[cyclic_r0.clone(), cyclic_r1]).is_none());
}
