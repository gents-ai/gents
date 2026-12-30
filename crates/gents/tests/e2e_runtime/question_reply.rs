use gents_inference::test_support::scripted_backend::{StreamChunk, StreamPlan, StreamResponse};
use gents_protocol::document_query::{Filter, Query, Selection};
use gents_protocol::operations::request::MessageSendInput;
use gents_protocol::operations::request::{RequestOperationError, RequestReceipt};
use gents_protocol::question::{Question, QuestionReply, QuestionResponse};
use gents_protocol::row::{QuestionAnswerRow, QuestionRow};
use gents_protocol::schemas::{QUESTION_ANSWER_NAME, QUESTION_NAME};
use gents_store::config_client::ConfigAccess;
use gents_store::identity::{KeyIdentity, NodeIdentity};

use crate::support::accepted_turn::{boot_prepared_accepted_turn, AcceptedTurnRuntime};
use crate::support::live_inference::{request_terminal_rows, wait_for_request_terminal};
use crate::support::signed_turn::{prepare_signed_turn_with_plans, SignedTurn};
use crate::support::trial_store;
use gents_store::test_support::TestStore;

const BACKEND_ID: &str = "question-reply-backend";
const MODEL: &str = "question-reply-model";
const DECISION: &str = "Decision on Probe";

fn ask_call(marker: &str) -> StreamPlan {
    let arguments = serde_json::json!({
        "title": "Probe",
        "question": {
            "prompt": "Which size?",
            "options": [{"id": "small", "label": "Small"}, {"id": "large", "label": "Large"}],
        },
    });
    StreamPlan::current_authored_user(
        marker,
        vec![
            StreamResponse::streams(
                marker,
                vec![StreamChunk::tool_call(
                    "ask-call",
                    "ask",
                    arguments.to_string(),
                )],
            ),
            StreamResponse::completes(marker, ["asked"]),
        ],
    )
}

fn answered() -> StreamPlan {
    StreamPlan::current_authored_user(
        DECISION,
        vec![StreamResponse::completes(DECISION, ["answer received"])],
    )
}

async fn boot(
    db: &TestStore,
    prompt: &str,
    session_id: &str,
    plans: Vec<StreamPlan>,
) -> (AcceptedTurnRuntime, SignedTurn) {
    let (prepared, turn) =
        prepare_signed_turn_with_plans(db, BACKEND_ID, MODEL, prompt, session_id, prompt, plans)
            .await
            .unwrap();
    let agent = gents::Gents::from_default_agent_documents(
        db.node.clone(),
        db.node_identity.clone(),
        gents::DocumentRuntimeOptions {
            backend_admission: Some(db.backend_admission()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let runtime = boot_prepared_accepted_turn(db, prepared, agent).await;
    assert_eq!(
        wait_for_request_terminal(&turn.client, prompt).await,
        "completed"
    );
    (runtime, turn)
}

async fn questions(turn: &SignedTurn) -> Vec<QuestionRow> {
    use gents_protocol::document_query::fields::question as fields;
    let query = Query::select(Selection::all().field(fields::DOC_ID)).render();
    let response = turn.client.read(&query).await.unwrap();
    serde_json::from_value(response["data"][QUESTION_NAME].clone()).unwrap()
}

async fn answers(turn: &SignedTurn, question: &str) -> Vec<QuestionAnswerRow> {
    use gents_protocol::document_query::fields::question_answer as fields;
    let query = Query::select(Selection::all().field(fields::DOC_ID))
        .filter(Filter::eq(fields::QUESTION_DOC_ID, question))
        .render();
    let response = turn.client.read(&query).await.unwrap();
    serde_json::from_value(response["data"][QUESTION_ANSWER_NAME].clone()).unwrap()
}

/// `signer`'s reply to `question`, sent as a client sends it.
async fn send_reply(
    access: &ConfigAccess,
    signer: &dyn NodeIdentity,
    turn: &SignedTurn,
    question: &QuestionRow,
    request_id: &str,
) -> Result<RequestReceipt, RequestOperationError> {
    let response = QuestionResponse {
        option_ids: vec!["small".into()],
        ..Default::default()
    };
    let content = Question::from_payload(&question.question)
        .unwrap()
        .reply_content(&question.title, &response)
        .unwrap();
    let input = gents_protocol::request_input::RequestInput {
        question_reply: Some(QuestionReply {
            source_doc_id: question.doc_id.clone(),
            question_hash: gents_session::session::question::question_hash(&question.question),
            answer: response,
        }),
        ..Default::default()
    };
    gents::operations::request::send(
        access,
        signer,
        MessageSendInput {
            node_did: turn.node_did.clone(),
            session_id: question.session_id.clone(),
            agent_did: question.reply_agent_did.clone(),
            request_id: Some(request_id.into()),
            content,
            input,
            delivery: Default::default(),
            valid_until: None,
        },
    )
    .await
}

/// The addressee's reply to `question`.
async fn reply(turn: &SignedTurn, question: &QuestionRow, request_id: &str) -> String {
    send_reply(&turn.client, &turn.user, turn, question, request_id)
        .await
        .unwrap()
        .request_id
}

async fn assert_answered(turn: &SignedTurn, question: &QuestionRow, request_id: &str) {
    assert_eq!(
        wait_for_request_terminal(&turn.client, request_id).await,
        "completed"
    );
    let [now] = questions(turn).await.try_into().unwrap();
    assert_eq!(now.status, "answered");
    let [answer] = answers(turn, &question.doc_id).await.try_into().unwrap();
    let rows = turn
        .client
        .execute(&format!(
            r#"{{AgentRequest(filter: {{request_id: {{_eq: "{request_id}"}}}}) {{_docID}}}}"#
        ))
        .await
        .unwrap();
    assert_eq!(
        answer.reply_request_doc_id.as_deref(),
        rows["data"]["AgentRequest"][0]["_docID"].as_str()
    );
}

#[nuclei::test(threads = 2)]
async fn an_asked_question_is_answered_through_submit_and_claim() {
    let db = trial_store("question-reply-interactive").await;
    let prompt = "question-probe-ask";
    let (runtime, turn) = boot(
        &db,
        prompt,
        "question-session",
        vec![ask_call(prompt), answered()],
    )
    .await;
    let [question] = questions(&turn).await.try_into().unwrap();
    assert_eq!(question.status, "open");
    assert_eq!(question.addressee_did, turn.user.did());
    assert_eq!(question.session_id.as_deref(), Some("question-session"));
    let unseen = QuestionRow {
        doc_id: "bae-00000000-0000-0000-0000-000000000000".into(),
        ..question.clone()
    };
    let refused = send_reply(&turn.client, &turn.user, &turn, &unseen, "unseen-reply").await;
    assert!(
        matches!(
            &refused,
            Err(RequestOperationError::QuestionCause { question_id, .. })
                if *question_id == unseen.doc_id
        ),
        "{refused:?}"
    );
    let request_id = reply(&turn, &question, "question-reply").await;
    assert_answered(&turn, &question, &request_id).await;
    runtime.shutdown().await;
}

const SCHEDULE: &str = "question-probe-schedule";

/// A Task whose interval Trigger is due at once, so the runtime fires it.
async fn schedule_now(turn: &SignedTurn, prompt: &str) {
    use gents_documents::{DesiredStateApplyDocument, DesiredStateApplyPlan};
    use gents_store::collection::Collection;
    let owner = &turn.node_did;
    let plan = DesiredStateApplyPlan::new(
        [
            (
                Collection::Task,
                serde_json::json!({"node_did": owner, "task_id": "question-probe-task",
                    "display_name": "question probe", "agent_did": turn.agent.did(),
                    "prompt_template": prompt}),
            ),
            (
                Collection::Schedule,
                serde_json::json!({"node_did": owner, "schedule_id": SCHEDULE,
                    "cadence": {"kind": "interval", "interval_secs": 86_400}}),
            ),
            (
                Collection::Trigger,
                serde_json::json!({"node_did": owner, "trigger_id": SCHEDULE,
                    "task_id": "question-probe-task",
                    "source": {"kind": "schedule", "schedule_id": SCHEDULE},
                    "enabled": true, "concurrency": "serial"}),
            ),
        ]
        .into_iter()
        .map(|(collection, value)| DesiredStateApplyDocument {
            collection,
            add: value.clone(),
            update: value,
        })
        .collect(),
    )
    .unwrap();
    turn.client
        .transact_write("test.question_reply.schedule", |txn| {
            let plan = &plan;
            Box::pin(async move {
                gents_documents::apply_desired_state_plan(
                    txn,
                    plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

async fn fired_request(turn: &SignedTurn) -> String {
    let query = format!(
        r#"{{ AgentRequest(filter: {{ caused_by_trigger_id: {{ _eq: "{SCHEDULE}" }} }}, limit: 2) {{ request_id }} }}"#
    );
    let data = gents_store::test_support::rows_when(&turn.client, "AgentRequest", &query, |data| {
        data["AgentRequest"]
            .as_array()
            .is_some_and(|rows| rows.len() == 1)
    })
    .await;
    data["AgentRequest"][0]["request_id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[nuclei::test(threads = 2)]
async fn a_trigger_run_question_is_answered_by_the_node_owner() {
    let db = trial_store("question-reply-trigger").await;
    let setup = "question-probe-setup";
    let trigger = "question-probe-trigger";
    let (runtime, turn) = boot(
        &db,
        setup,
        "setup-session",
        vec![
            StreamPlan::current_authored_user(
                setup,
                vec![StreamResponse::completes(setup, ["ready"])],
            ),
            ask_call(trigger),
            answered(),
        ],
    )
    .await;
    schedule_now(&turn, trigger).await;
    let trigger = fired_request(&turn).await;
    let trigger = trigger.as_str();
    let state = wait_for_request_terminal(&turn.client, trigger).await;
    assert_eq!(
        state,
        "completed",
        "{}",
        crate::support::live_inference::request_terminal_rows(&turn.client, trigger).await
    );
    let [question] = questions(&turn).await.try_into().unwrap();
    assert_eq!(question.addressee_did, turn.user.did());
    let request_id = reply(&turn, &question, "trigger-reply").await;
    assert_answered(&turn, &question, &request_id).await;
    let session = question.session_id.clone().unwrap();
    let query = format!(
        r#"{{AgentSession(filter: {{session_id: {{_eq: "{0}"}}}}) {{_docID requester_did}}
           AgentRequest(filter: {{session_id: {{_eq: "{0}"}}}}) {{request_id requester_did session_doc_id lifecycle_state}}}}"#,
        gents_store::graphql::escape_graphql_string(&session),
    );
    let rows = turn.agent_access.execute(&query).await.unwrap();
    let [owner] = rows["data"]["AgentSession"].as_array().unwrap().as_slice() else {
        panic!("one session carries the trigger run and its reply: {rows}")
    };
    assert_eq!(owner["requester_did"], turn.agent.did());
    assert_ne!(turn.agent.did(), turn.user.did());
    let requests = rows["data"]["AgentRequest"].as_array().unwrap();
    for id in [trigger, request_id.as_str()] {
        let row = requests
            .iter()
            .find(|row| row["request_id"] == id)
            .unwrap_or_else(|| panic!("{id} in the trigger session: {rows}"));
        assert_eq!(row["session_doc_id"], owner["_docID"], "{rows}");
    }
    runtime.shutdown().await;
}

/// A person on the node whose node access bypasses document access, so it
/// reads every question without holding `recipient` on any.
async fn bypassing_reader(db: &TestStore) -> (KeyIdentity, ConfigAccess) {
    let person = KeyIdentity::generate().unwrap();
    gents_store::test_support::grant_operator_user(&db.node, db.node_identity.as_ref(), &person)
        .await;
    ConfigAccess::local_as(
        db.node.clone(),
        identity::Did::new(db.node_identity.did()).unwrap(),
    )
    .grant_node_permission(
        &identity::Did::new(person.did()).unwrap(),
        acp::nac::NodePermission::DacBypass,
    )
    .await
    .unwrap();
    let access = ConfigAccess::Graphql(
        gents_store::config_client::GraphqlEndpoint::as_principal(
            db.graphql_endpoint(),
            person.did(),
        )
        .with_client_signing_capability(person.client_signing_capability().unwrap())
        .unwrap(),
    );
    (person, access)
}

#[nuclei::test(threads = 2)]
async fn a_reader_who_may_not_answer_passes_submit_and_the_claim_refuses_it() {
    let db = trial_store("question-reply-bypass").await;
    let prompt = "question-probe-bypass";
    let (runtime, turn) = boot(
        &db,
        prompt,
        "question-session",
        vec![ask_call(prompt), answered()],
    )
    .await;
    let [question] = questions(&turn).await.try_into().unwrap();
    let (admin, admin_access) = bypassing_reader(&db).await;
    let node_did = turn.node_did.clone();
    let admin_did = admin.did().to_owned();
    turn.client
        .transact_write("test.question_reply.administer", |txn| {
            let (node_did, admin_did) = (&node_did, &admin_did);
            Box::pin(async move {
                gents_documents::grant_node_administration(txn, node_did, admin_did).await
            })
        })
        .await
        .unwrap();
    send_reply(&admin_access, &admin, &turn, &question, "bypass-reply")
        .await
        .expect("submit admits a signer who reads the question");
    let rows = request_terminal_rows(&turn.client, "bypass-reply").await;
    let refused = &rows["AgentRequest"][0];
    assert_eq!(refused["lifecycle_state"], "failed", "{rows}");
    assert_eq!(
        refused["failure_reason"],
        format!(
            "question {} refused this request: the signer may not answer this question",
            question.doc_id
        )
        .as_str(),
        "{rows}"
    );
    assert_eq!(refused["terminal_output"]["kind"], "no_message", "{rows}");
    assert_eq!(rows["InferenceCall"], serde_json::json!([]), "{rows}");
    assert_eq!(rows["AgentToolCall"], serde_json::json!([]), "{rows}");
    let [still] = questions(&turn).await.try_into().unwrap();
    assert_eq!(still.status, "open");
    assert!(answers(&turn, &question.doc_id).await.is_empty());
    let request_id = reply(&turn, &question, "question-reply").await;
    assert_answered(&turn, &question, &request_id).await;
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn the_client_send_path_does_not_carry_the_asking_agents_own_reply() {
    let db = trial_store("question-reply-self").await;
    let prompt = "question-probe-self";
    let (runtime, turn) = boot(
        &db,
        prompt,
        "question-session",
        vec![ask_call(prompt), answered()],
    )
    .await;
    let [question] = questions(&turn).await.try_into().unwrap();
    let refused = send_reply(
        &turn.agent_access,
        turn.agent.as_ref(),
        &turn,
        &question,
        "self-reply",
    )
    .await;
    assert!(
        matches!(&refused, Err(RequestOperationError::NodeUnavailable { .. })),
        "{refused:?}"
    );
    let [still] = questions(&turn).await.try_into().unwrap();
    assert_eq!(still.status, "open");
    assert!(answers(&turn, &question.doc_id).await.is_empty());
    runtime.shutdown().await;
}

#[nuclei::test(threads = 2)]
async fn a_turn_withholding_ask_offers_no_ask_tool_to_the_provider() {
    let db = trial_store("question-withhold-ask").await;
    let open_prompt = "question-probe-open";
    let withheld_prompt = "question-probe-withheld";
    let (runtime, turn) = boot(
        &db,
        open_prompt,
        "question-withhold-session",
        vec![
            StreamPlan::current_authored_user(
                open_prompt,
                vec![StreamResponse::completes(open_prompt, ["open ok"])],
            ),
            StreamPlan::current_authored_user(
                withheld_prompt,
                vec![StreamResponse::completes(withheld_prompt, ["withheld ok"])],
            ),
        ],
    )
    .await;
    let receipt = gents::operations::request::send(
        &turn.client,
        &turn.user,
        MessageSendInput {
            node_did: turn.node_did.clone(),
            session_id: Some("question-withhold-session".into()),
            agent_did: Some(turn.agent.did().to_owned()),
            request_id: Some("withheld-ask-turn".into()),
            content: withheld_prompt.into(),
            input: gents_protocol::request_input::RequestInput {
                withhold_ask: true,
                ..Default::default()
            },
            delivery: Default::default(),
            valid_until: None,
        },
    )
    .await
    .unwrap();
    assert_eq!(
        wait_for_request_terminal(&turn.client, &receipt.request_id).await,
        "completed"
    );
    let tool_names = |body: &serde_json::Value| {
        body["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| {
                tool["function"]["name"]
                    .as_str()
                    .or_else(|| tool["name"].as_str())
                    .map(str::to_owned)
            })
            .collect::<Vec<_>>()
    };
    let bodies = runtime.backend.observed_completion_bodies();
    assert_eq!(bodies.len(), 2, "expected open turn then withheld turn");
    assert!(
        tool_names(&bodies[0]).contains(&"ask".to_owned()),
        "normal turn must offer ask: {:?}",
        tool_names(&bodies[0])
    );
    assert!(
        !tool_names(&bodies[1]).contains(&"ask".to_owned()),
        "withhold_ask turn must not offer ask: {:?}",
        tool_names(&bodies[1])
    );
    let system_text = |body: &serde_json::Value| {
        if let Some(instructions) = body["instructions"].as_str() {
            return instructions.to_owned();
        }
        if let Some(system) = body["system"].as_str() {
            return system.to_owned();
        }
        body["messages"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|msg| matches!(msg["role"].as_str(), Some("system" | "developer")))
            .map(|msg| {
                if let Some(text) = msg["content"].as_str() {
                    text.to_owned()
                } else if let Some(parts) = msg["content"].as_array() {
                    parts
                        .iter()
                        .filter_map(|part| part["text"].as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    msg["content"].to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let open_preamble = system_text(&bodies[0]);
    let withheld_preamble = system_text(&bodies[1]);
    assert!(
        open_preamble.contains("You have access to these tools:") && open_preamble.contains("ask"),
        "normal turn preamble must advertise ask: {open_preamble} (body: {})",
        bodies[0]
    );
    assert!(
        !withheld_preamble.contains("You have access to these tools: ask.")
            && !withheld_preamble.contains(", ask.")
            && !withheld_preamble.contains(", ask,"),
        "withhold_ask turn preamble must omit ask: {withheld_preamble}"
    );
    runtime.shutdown().await;
}
