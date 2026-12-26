use super::{manifest, DocRef, Effect, Hook, Outcome, ResumeOnMessage, Row, Write};
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::request_admission::RequestPurpose;
use gents_protocol::request_input::{GoalAssignmentInput, RequestInput};
use gents_protocol::row::AgentRequest;
use gents_protocol::session::FILED_UNDER_ID;
use gents_session::request::hooks::registry::ClaimApplied;

const NODE: &str = "did:key:node";
const AGENT: &str = "did:key:agent";
const REQUESTER: &str = "did:key:user";
const SESSION: &str = "session-message-resume";
const SESSION_DOC: &str = "session-doc";
const GOAL_DOC: &str = "goal-doc";
const AT: &str = "2026-11-11T12:00:00Z";

fn doc(id: u64) -> String {
    format!("physical-{id}")
}

fn goal_id(id: u64) -> String {
    format!("goal-{id}")
}

fn session_row() -> Row {
    Row {
        doc: DocRef::new("AgentSession", SESSION_DOC),
        revision: 1,
        value: serde_json::json!({
            "_docID": SESSION_DOC,
            "session_id": SESSION,
            "node_did": NODE,
            "requester_did": REQUESTER,
            "agent_did": AGENT,
            "created_at": "2026-11-11T00:00:00Z",
        }),
    }
}

fn goal_row(
    status: GoalStatus,
    wrapup_requested: bool,
    wrapup_completed: bool,
    goal: u64,
    root: Option<u64>,
) -> Row {
    Row {
        doc: DocRef::new("Goal", GOAL_DOC),
        revision: 1,
        value: serde_json::json!({
            "_docID": GOAL_DOC,
            "goal_id": goal_id(goal),
            "session_id": SESSION,
            "session_doc_id": SESSION_DOC,
            FILED_UNDER_ID: SESSION_DOC,
            "node_did": NODE,
            "agent_did": AGENT,
            "objective": "resume the blocked goal",
            "status": status.as_str(),
            "assignment_root_request_doc_id": root.map(doc),
            "continuation_sequence": 0,
            "tokens_used": 0,
            "active_time_seconds": 0,
            "wrapup_requested": wrapup_requested,
            "wrapup_completed": wrapup_completed,
            "created_at": "2026-11-11T00:00:00Z",
            "updated_at": "2026-11-11T00:00:00Z",
        }),
    }
}

fn claimed_user_message(request_doc: u64, reference: Option<GoalAssignmentInput>) -> ClaimApplied {
    ClaimApplied {
        request: AgentRequest {
            purpose: RequestPurpose::Normal,
            doc_id: doc(request_doc),
            request_id: format!("request-{request_doc}"),
            node_did: NODE.into(),
            requester_did: Some(REQUESTER.into()),
            agent_did: AGENT.into(),
            session_id: SESSION.into(),
            content: "Here is the answer.".into(),
            retry_parent_request_doc_id: None,
            max_total_tokens: None,
            max_turns: None,
            input: RequestInput {
                goal_assignment: reference,
                ..RequestInput::default()
            },
            execution_origin: Some("interactive".into()),
            created_at: AT.into(),
            deadline: None,
            execution_generation: None,
            execution_lease_secs: None,
            execution_lease_expires_at: None,
            executed_model_name: None,
            executed_reasoning_effort: None,
            executed_service_tier: None,
            executed_inference_profile_id: None,
            executed_runtime_generation: None,
            request_hop: 0,
            interrupt_generation: None,
            caused_by_parent_request_id: None,
            caused_by_parent_request_doc_id: None,
            caused_by_parent_tool_call_id: None,
            caused_by_parent_tool_call_doc_id: None,
            caused_by_trigger_id: None,
            caused_by_trigger_kind: None,
            caused_by_source_doc_id: None,
            caused_by_correlation: None,
            caused_by_trigger_context: None,
            workspace_id: None,
            workspace_owner_node_did: None,
            workspace_authority: None,
            workspace_seal_hash: None,
        },
        fire: None,
        actor: Some(AGENT.into()),
        client: true,
        at: AT.into(),
    }
}

#[test]
fn generated_goal_message_resume_cases_fence_resume_on_message_hook() {
    let hook = ResumeOnMessage {
        manifest: manifest(),
    };
    gents_lean_vocab::families::contracts_goal_message_resume::replay::<GoalStatus>(|case| {
        let reference = case
            .request_reference
            .as_ref()
            .map(|reference| GoalAssignmentInput {
                goal_id: goal_id(reference.goal),
                root_request_doc_id: reference.root.map(doc),
            });
        let event = claimed_user_message(case.request_doc, reference);
        let rows = [
            vec![session_row()],
            vec![goal_row(
                case.status,
                case.wrapup_requested,
                case.wrapup_completed,
                case.goal_id,
                case.goal_root,
            )],
        ];
        assert_eq!(hook.reads(&event).len(), 2, "{}: declared reads", case.name);
        let Outcome::Proceed { effects, .. } = hook.decide(&event, &rows) else {
            panic!(
                "{}: ResumeOnMessage refused a valid modeled case",
                case.name
            );
        };
        let update = effects.iter().find_map(|effect| match effect {
            Effect::Write(Write::Update { doc, value, .. }) if doc.doc_id == GOAL_DOC => {
                Some(value)
            }
            _ => None,
        });
        match update {
            Some(value) => {
                let status = GoalStatus::parse(
                    value["status"]
                        .as_str()
                        .expect("resumed update writes status"),
                )
                .expect("resumed status parses");
                gents_lean_vocab::families::contracts_goal_message_resume::GoalMessageResumeOutput {
                    resumed: true,
                    status,
                    wrapup_requested: value["wrapup_requested"]
                        .as_bool()
                        .expect("resumed update writes wrapup_requested"),
                    wrapup_completed: value["wrapup_completed"]
                        .as_bool()
                        .expect("resumed update writes wrapup_completed"),
                }
            }
            None => {
                gents_lean_vocab::families::contracts_goal_message_resume::GoalMessageResumeOutput {
                    resumed: false,
                    status: case.status,
                    wrapup_requested: case.wrapup_requested,
                    wrapup_completed: case.wrapup_completed,
                }
            }
        }
    });
}
