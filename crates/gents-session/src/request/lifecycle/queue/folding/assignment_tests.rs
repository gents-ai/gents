use super::*;
use gents_protocol::request_admission::{
    AgentRequestAdmissionRecord, AgentRequestCreate, RequestScope,
};
use gents_protocol::request_input::{GoalAssignmentInput, QueueDelivery};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use serde_json::{json, Value};

async fn row(
    identity: &KeyIdentity,
    doc: &str,
    reference: &Value,
    delivery: Option<QueueDelivery>,
) -> AgentRequestRow {
    let mut create = AgentRequestCreate::base(
        RequestPurpose::Normal,
        doc,
        RequestScope::new(identity.did(), identity.did(), "agent", "session"),
        "authored message",
        "interactive",
        "2026-10-21T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(identity.did()),
    );
    create.input.goal_assignment =
        serde_json::from_value::<Option<GoalAssignmentInput>>(reference.clone()).unwrap();
    if let Some(delivery) = delivery {
        create.input.queue = Some(RequestQueue {
            source: QueueSource::User,
            policy: QueuePolicy::Append,
            delivery,
            position: None,
            key: None,
            queued_after_request_id: Some("head-physical".into()),
            interrupted_request_id: None,
            background_completion_wake_version: None,
        });
    }
    crate::request::admission::sign_agent_request_create(identity, &mut create)
        .await
        .unwrap();
    let mut value = serde_json::to_value(&create).unwrap();
    value.as_object_mut().unwrap().remove("admission");
    value["_docID"] = json!(doc);
    value["admission_kind"] = json!(create.admission.kind.as_str());
    value["admission_signer_did"] = json!(create.admission.signer_did);
    value["admission_signature"] = json!(bs58::encode(create.admission.signature).into_string());
    value["lifecycle_state"] = json!("pending");
    let row: AgentRequestRow = serde_json::from_value(value).unwrap();
    gents_store::identity::request_receipt::verify_request_receipt_signature(&row).unwrap();
    row
}

fn reference_value(reference: Option<(&str, Option<&str>)>) -> Value {
    match reference {
        Some((goal_id, root_request_doc_id)) => json!({
            "goal_id": goal_id,
            "root_request_doc_id": root_request_doc_id,
        }),
        None => Value::Null,
    }
}

async fn head_and_candidate(
    identity: &KeyIdentity,
    head: &Value,
    candidate: &Value,
) -> (AgentRequest, AgentRequestRow) {
    let head = row(identity, "head-physical", head, None).await;
    let head = AgentRequest::try_from(head).unwrap();
    let candidate = row(
        identity,
        "candidate-physical",
        candidate,
        Some(QueueDelivery::Steer),
    )
    .await;
    (head, candidate)
}

#[nuclei::test]
async fn goal_assignment_folding_follows_the_lean_model() {
    let cases = gents_lean_vocab::families::goal_queue_assignment_contracts_fold_decision::cases();
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
    for case in &cases {
        let (head, candidate) = head_and_candidate(
            &identity,
            &reference_value(case.input.head_reference.as_ref().map(|reference| {
                (
                    reference.goal_id.as_str(),
                    reference.root_request_doc_id.as_deref(),
                )
            })),
            &reference_value(case.input.candidate_reference.as_ref().map(|reference| {
                (
                    reference.goal_id.as_str(),
                    reference.root_request_doc_id.as_deref(),
                )
            })),
        )
        .await;
        case.check(
            gents_lean_vocab::families::goal_queue_assignment_contracts_fold_decision::FoldOutput {
                fold: folds_into(&head, &candidate, chrono::Utc::now()),
            },
        );
    }
}

#[nuclei::test]
async fn goal_assignment_steering_follows_the_lean_model() {
    let cases = gents_lean_vocab::families::goal_queue_assignment_contracts_steer_decision::cases();
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
    for case in &cases {
        let (head, candidate) = head_and_candidate(
            &identity,
            &reference_value(case.input.head_reference.as_ref().map(|reference| {
                (
                    reference.goal_id.as_str(),
                    reference.root_request_doc_id.as_deref(),
                )
            })),
            &reference_value(case.input.candidate_reference.as_ref().map(|reference| {
                (
                    reference.goal_id.as_str(),
                    reference.root_request_doc_id.as_deref(),
                )
            })),
        )
        .await;
        case.check(
            gents_lean_vocab::families::goal_queue_assignment_contracts_steer_decision::SteerOutput {
                steer: super::super::intake::steering_compatible(
                    &head,
                    &candidate,
                    chrono::Utc::now(),
                ),
            },
        );
    }
}

#[nuclei::test]
async fn steer_folders_follow_the_lean_model() {
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
    let now = chrono::Utc::now();
    let folder = |id: Option<u64>| id.map(|id| format!("/work/{id}"));
    for case in gents_lean_vocab::families::contracts_steer_folder::cases() {
        let mut head = row(&identity, "head-physical", &Value::Null, None).await;
        head.input.get_or_insert_with(RequestInput::default).cwd = folder(case.input.head_folder);
        let head = AgentRequest::try_from(head).unwrap();
        let mut candidate = row(
            &identity,
            "candidate-physical",
            &Value::Null,
            Some(QueueDelivery::Steer),
        )
        .await;
        candidate
            .input
            .get_or_insert_with(RequestInput::default)
            .cwd = folder(case.input.steer_folder);
        let steers = super::super::intake::steering_compatible(&head, &candidate, now);
        assert_eq!(folds_into(&head, &candidate, now), steers);
        case.check(steers);
    }
}

#[nuclei::test]
async fn unrestricted_run_mismatch_refuses_folding_and_steering() {
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
    let now = chrono::Utc::now();
    for (head_unrestricted, candidate_unrestricted, expected_match) in [
        (false, false, true),
        (true, true, true),
        (false, true, false),
        (true, false, false),
    ] {
        let mut head_row = row(&identity, "head-physical", &Value::Null, None).await;
        head_row
            .input
            .get_or_insert_with(RequestInput::default)
            .unrestricted_run = head_unrestricted;
        let head = AgentRequest::try_from(head_row).unwrap();
        let mut candidate = row(
            &identity,
            "candidate-physical",
            &Value::Null,
            Some(QueueDelivery::Steer),
        )
        .await;
        candidate
            .input
            .get_or_insert_with(RequestInput::default)
            .unrestricted_run = candidate_unrestricted;

        assert_eq!(
            folds_into(&head, &candidate, now),
            expected_match,
            "folds_into head={head_unrestricted} candidate={candidate_unrestricted}"
        );
        assert_eq!(
            super::super::intake::steering_compatible(&head, &candidate, now),
            expected_match,
            "steering_compatible head={head_unrestricted} candidate={candidate_unrestricted}"
        );
        let reachable = super::super::intake::steer_reachable(
            &head,
            vec![candidate],
            "candidate-physical",
            now,
        );
        if expected_match {
            assert!(
                reachable.is_ok(),
                "matching unrestricted_run={head_unrestricted} must be reachable: {reachable:?}"
            );
        } else {
            assert!(
                matches!(
                    reachable,
                    Err(super::super::intake::SteerAdmissionRefusal::Incompatible)
                ),
                "mismatched head={head_unrestricted} candidate={candidate_unrestricted} must refuse Incompatible, got {reachable:?}"
            );
        }
    }
}

#[nuclei::test]
async fn withhold_ask_and_question_reply_enforce_folding_and_steering_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(temp.path().join("owner.key"), None).unwrap();
    let now = chrono::Utc::now();

    for (head_withhold, candidate_withhold, expected_match) in [
        (false, false, true),
        (true, true, true),
        (false, true, false),
        (true, false, false),
    ] {
        let mut head_row = row(&identity, "head-physical", &Value::Null, None).await;
        head_row
            .input
            .get_or_insert_with(RequestInput::default)
            .withhold_ask = head_withhold;
        let head = AgentRequest::try_from(head_row).unwrap();
        let mut candidate = row(
            &identity,
            "candidate-physical",
            &Value::Null,
            Some(QueueDelivery::Steer),
        )
        .await;
        candidate
            .input
            .get_or_insert_with(RequestInput::default)
            .withhold_ask = candidate_withhold;
        assert_eq!(
            folds_into(&head, &candidate, now),
            expected_match,
            "folds_into withhold_ask head={head_withhold} candidate={candidate_withhold}"
        );
        assert_eq!(
            super::super::intake::steering_compatible(&head, &candidate, now),
            expected_match,
            "steering_compatible withhold_ask head={head_withhold} candidate={candidate_withhold}"
        );
    }

    let head =
        AgentRequest::try_from(row(&identity, "head-physical", &Value::Null, None).await).unwrap();
    let mut reply_candidate = row(
        &identity,
        "candidate-reply",
        &Value::Null,
        Some(QueueDelivery::Steer),
    )
    .await;
    reply_candidate
        .input
        .get_or_insert_with(RequestInput::default)
        .question_reply = Some(gents_protocol::question::QuestionReply {
        source_doc_id: "question-1".into(),
        question_hash: "hash-1".into(),
        answer: gents_protocol::question::QuestionResponse {
            option_ids: vec!["small".into()],
            ..Default::default()
        },
    });
    assert!(!folds_into(&head, &reply_candidate, now));
    assert!(!super::super::intake::steering_compatible(
        &head,
        &reply_candidate,
        now
    ));
}
