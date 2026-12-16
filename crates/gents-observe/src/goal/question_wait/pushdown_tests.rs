use gents_protocol::{
    goal_control::{GoalRevision, ObservedGoal, SessionGoalObservation},
    request_admission::{
        AgentRequestAdmissionRecord, AgentRequestCreate, RequestPurpose, RequestScope,
    },
    request_input::GoalAssignmentInput,
    request_lifecycle::RequestLifecycleState,
    row::{AgentRequestRow, MailboxItemRow, QuestionRow},
    session::SessionRequestObservation,
};
use gents_store::identity::{KeyIdentity, NodeIdentity};
use serde_json::json;

#[nuclei::test]
async fn question_wait_requires_the_authenticated_current_goal_assignment() {
    let home = tempfile::tempdir().unwrap();
    let identity = KeyIdentity::load_or_create(home.path().join("node.key"), None).unwrap();
    let did = identity.did();
    let mut request = AgentRequestCreate::base(
        RequestPurpose::Normal,
        "request",
        RequestScope::new(did, did, "agent", "chat"),
        "Start the goal",
        "interactive",
        "2026-10-21T00:00:00Z",
        AgentRequestAdmissionRecord::local_self(did),
    );
    request.input.goal_assignment = Some(GoalAssignmentInput {
        goal_id: "goal".into(),
        root_request_doc_id: None,
    });
    request.admission.signature = identity.sign(&request.signing_payload()).await.unwrap();
    let mut row = serde_json::to_value(&request).unwrap();
    row.as_object_mut().unwrap().remove("admission");
    row["_docID"] = json!("physical-root");
    row["admission_kind"] = json!(request.admission.kind.as_str());
    row["admission_signer_did"] = json!(request.admission.signer_did);
    row["admission_signature"] = json!(bs58::encode(&request.admission.signature).into_string());
    row["lifecycle_state"] = json!("completed");
    let root: AgentRequestRow = serde_json::from_value(row).unwrap();
    let goal: crate::goal::GoalDocument = serde_json::from_value(json!({
        "_docID":"goal-document", "goal_id":"goal", "node_did":did, "session_id":"chat",
        "assignment_root_request_doc_id":"physical-root", "status":"active"
    }))
    .unwrap();
    let now = chrono::Utc::now();
    let observed = SessionGoalObservation {
        version: 1,
        node_did: did.into(),
        agent_did: did.into(),
        session_id: "chat".into(),
        session_doc_id: "session-document".into(),
        requester_did: Some(did.into()),
        observed_at: now.to_rfc3339(),
        signature: Vec::new(),
        goal: Some(ObservedGoal {
            revision: GoalRevision {
                document: goal.doc_id.clone(),
                composite: "goal-commit".into(),
            },
            assignment_root_request_doc_id: goal.assignment_root_request_doc_id.clone(),
            snapshot: crate::goal::snapshot(&goal, now),
        }),
    };
    let latest = SessionRequestObservation {
        request_doc_id: "physical-root".into(),
        request_id: "request".into(),
        lifecycle_state: RequestLifecycleState::Completed,
    };
    let item: MailboxItemRow = serde_json::from_value(json!({
        "_docID":"question", "item_key":"question", "requester_did":did, "node_did":did,
        "target_node_did":did, "target_agent_did":"agent", "session_id":"chat", "request_id":"request",
        "status":"open", "kind":"ask", "action":"start_request", "title":"Next step",
        "payload":json!({"version":2,"prompt":"Next step?","options":[],"allow_free_text":true}).to_string(),
        "source_kind":"agent", "source_id":"question-source", "created_at":now.to_rfc3339(),
    })).unwrap();
    for fault in [
        "none",
        "created-in-turn",
        "bound-followup",
        "untagged-followup",
        "unbound-goal",
        "wrong-physical-reference",
        "foreign-row",
        "old-assignment",
        "other-goal",
        "other-requester",
        "changed-receipt",
        "missing-parent",
        "duplicate-parent",
        "interrupted",
        "wrong-current-request",
    ] {
        let mut observation = observed.clone();
        let mut latest = latest.clone();
        let mut requests = vec![root.clone()];
        let mut item = item.clone();
        match fault {
            "created-in-turn" | "wrong-physical-reference" => {
                let mut signed = request.clone();
                signed.input.goal_assignment = if fault == "created-in-turn" {
                    None
                } else {
                    Some(GoalAssignmentInput {
                        goal_id: "goal".into(),
                        root_request_doc_id: Some("other-root".into()),
                    })
                };
                signed.admission.signature =
                    identity.sign(&signed.signing_payload()).await.unwrap();
                let mut row = serde_json::to_value(&requests[0]).unwrap();
                row["_docID"] = json!(requests[0].doc_id);
                row["input"] = serde_json::to_value(&signed.input).unwrap();
                row["admission_signature"] =
                    json!(bs58::encode(signed.admission.signature).into_string());
                requests[0] = serde_json::from_value(row).unwrap();
            }
            "bound-followup" | "untagged-followup" => {
                let mut followup = AgentRequestCreate::base(
                    RequestPurpose::Normal,
                    "followup-request",
                    RequestScope::new(did, did, "agent", "chat"),
                    "Follow up on the goal",
                    "interactive",
                    "2026-10-21T00:01:00Z",
                    AgentRequestAdmissionRecord::local_self(did),
                );
                followup.input.goal_assignment =
                    (fault == "bound-followup").then(|| GoalAssignmentInput {
                        goal_id: "goal".into(),
                        root_request_doc_id: Some("physical-root".into()),
                    });
                followup.admission.signature =
                    identity.sign(&followup.signing_payload()).await.unwrap();
                let mut row = serde_json::to_value(&followup).unwrap();
                row.as_object_mut().unwrap().remove("admission");
                row["_docID"] = json!("physical-followup");
                row["admission_kind"] = json!(followup.admission.kind.as_str());
                row["admission_signer_did"] = json!(followup.admission.signer_did);
                row["admission_signature"] =
                    json!(bs58::encode(&followup.admission.signature).into_string());
                row["lifecycle_state"] = json!("completed");
                let followup_row: AgentRequestRow = serde_json::from_value(row).unwrap();
                requests.push(followup_row);
                latest.request_doc_id = "physical-followup".into();
                latest.request_id = "followup-request".into();
                item.request_id = Some("followup-request".into());
            }
            "unbound-goal" => {
                observation
                    .goal
                    .as_mut()
                    .unwrap()
                    .assignment_root_request_doc_id = None;
            }
            "foreign-row" => {
                let mut foreign = root.clone();
                foreign.node_did = Some("other-node".into());
                foreign.session_id = Some("other-chat".into());
                requests.insert(0, foreign);
            }
            "old-assignment" => {
                observation
                    .goal
                    .as_mut()
                    .unwrap()
                    .assignment_root_request_doc_id = Some("other-root".into())
            }
            "other-goal" => {
                observation.goal.as_mut().unwrap().snapshot.goal_id = "other-goal".into()
            }
            "other-requester" => observation.requester_did = Some("other-person".into()),
            "changed-receipt" => requests[0].content = Some("changed after signing".into()),
            "missing-parent" => {
                requests.clear();
            }
            "duplicate-parent" => requests.push(root.clone()),
            "interrupted" => {
                requests[0].lifecycle_state = Some(RequestLifecycleState::Interrupted);
                latest.lifecycle_state = RequestLifecycleState::Interrupted;
            }
            "wrong-current-request" => latest.request_id = "different-logical-request".into(),
            _ => {}
        }
        let question = QuestionRow {
            doc_id: "question".into(),
            question_key: "question".into(),
            node_did: did.into(),
            asker_did: "agent".into(),
            addressee_did: did.into(),
            status: "open".into(),
            title: "Next step".into(),
            question: json!({"prompt": "Next step?", "options": [], "allow_free_text": true})
                .to_string(),
            session_id: Some("chat".into()),
            request_id: item.request_id.clone(),
            reply_agent_did: Some("agent".into()),
            created_at: now.to_rfc3339(),
            updated_at: None,
        };
        let expected = if matches!(
            fault,
            "none" | "foreign-row" | "created-in-turn" | "bound-followup"
        ) {
            vec!["question".to_string()]
        } else {
            Vec::new()
        };
        for (items, questions) in [
            (std::slice::from_ref(&item), &[][..]),
            (&[][..], std::slice::from_ref(&question)),
        ] {
            let actual = crate::goal::awaiting_goal_question_ids(
                &observation,
                &latest,
                &requests,
                items,
                questions,
                now,
            );
            assert_eq!(actual, expected, "{fault} ({} core)", questions.len());
        }
    }
}
