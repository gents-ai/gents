use gents_observe::goal::seed_goal_from_access;
use gents_protocol::goal_status::GoalStatus;
use gents_protocol::request_input::QueueDelivery;
use gents_protocol::row::AgentRequestRow;
use gents_store::graphql::escape_graphql_string;
use gents_store::test_support::snapshot_reader::SnapshotReader as _;
use gents_store::test_support::STALL_CEILING;

use crate::support::agent_requests::submit_user_request;
use crate::support::agent_requests::RequestActors;
use crate::support::builder_runtime::{builder_actors, fixture_agent, runtime_builder};
use crate::support::interrupt::{spawn_runtime, BootedAgent};
use crate::support::live_inference::wait_for_request_terminal;
use crate::support::trial_store;
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamPlan, StreamResponse,
};
use gents_store::test_support::TestStore;

const MODEL: &str = "goal-stop-model";
const BACKEND: &str = "goal-stop-backend";

fn blocked_report(marker: &str, id: &str, reason: &str) -> StreamResponse {
    StreamResponse::streams(
        marker,
        vec![StreamChunk::tool_call(
            id,
            "goal",
            serde_json::json!({
                "argv": ["update"],
                "options": {"status": "blocked", "reason": reason}
            })
            .to_string(),
        )],
    )
}

struct Booted {
    backend: ScriptedBackend,
    actors: RequestActors,
    runtime: BootedAgent,
    session: String,
    _db: TestStore,
}

async fn boot(test: &str, plan: StreamPlan) -> Booted {
    boot_with(test, vec![plan]).await
}

async fn boot_with(test: &str, plans: Vec<StreamPlan>) -> Booted {
    let backend = ScriptedBackend::start_with_plans(MODEL, plans).unwrap();
    let db = trial_store(test).await;
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let agent = fixture_agent(runtime_builder(&db, &actors), &actors, actors.agent_did())
        .backend_id(BACKEND)
        .model_name(MODEL)
        .stream_batch_ms(0)
        .deadline_duration_secs(60)
        .done()
        .build()
        .await
        .unwrap();
    let runtime = spawn_runtime(&db, agent).await;
    let session = format!("{test}-session");
    submit_user_request(
        actors.node_did(),
        &actors.fixture,
        &session,
        &format!("{test}-opening"),
        "Hello.",
        QueueDelivery::Queue,
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, &format!("{test}-opening")).await,
        "completed"
    );
    Booted {
        backend,
        actors,
        runtime,
        session,
        _db: db,
    }
}

/// The Goal row and its continuation requests, once `settled` holds of them.
async fn goal_when<F>(
    actors: &RequestActors,
    session: &str,
    settled: F,
) -> (serde_json::Value, Vec<AgentRequestRow>)
where
    F: Fn(&serde_json::Value, &[AgentRequestRow]) -> bool,
{
    let session = escape_graphql_string(session);
    let query = format!(
        r#"{{
            Goal(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ status blocked_reason wrapup_requested wrapup_completed }}
            AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }}, caused_by_trigger_kind: {{ _eq: "goal" }} }}) {{ {} }}
        }}"#,
        gents::SIGNED_REQUEST_FIELDS,
    );
    let decode = |data: &serde_json::Value| {
        serde_json::from_value::<Vec<AgentRequestRow>>(data["AgentRequest"].clone()).unwrap()
    };
    let mut goal_changes = actors.fixture.access.subscribe_changes("Goal").await;
    let mut request_changes = actors
        .fixture
        .access
        .subscribe_changes("AgentRequest")
        .await;
    let mut last_answer = String::new();
    let mut deadline = nuclei::time::Instant::now() + STALL_CEILING;
    let data = loop {
        let data = actors.fixture.access.read_data(&query).await;
        if data["Goal"]
            .as_array()
            .and_then(|goals| goals.first())
            .is_some_and(|goal| settled(goal, &decode(&data)))
        {
            break data;
        }
        let rendered = data.to_string();
        if rendered != last_answer {
            last_answer = rendered;
            deadline = nuclei::time::Instant::now() + STALL_CEILING;
        }
        let waited = nuclei::time::timeout_at(deadline, async {
            nuclei::select! {
                () = goal_changes.recv() => {}
                () = request_changes.recv() => {}
            }
        })
        .await;
        if waited.is_err() {
            panic!("goal_when: Goal/AgentRequest showed no new answer for {STALL_CEILING:?}; last: {last_answer}");
        }
    };
    let requests = decode(&data);
    (data["Goal"][0].clone(), requests)
}

fn all_terminal(requests: &[AgentRequestRow]) -> bool {
    requests.iter().all(|request| {
        request
            .lifecycle_state
            .is_some_and(|state| state.is_terminal())
    })
}

/// The failure that motivated one-report blocking: a model that rewords its
/// blocked reason every turn. Its first report pauses the Goal with no further
/// continuation; the user's next message resumes it, and the reworded second
/// report pauses it again at once.
#[nuclei::test(threads = 2)]
async fn a_reworded_blocked_report_pauses_the_goal_and_the_users_message_resumes_it() {
    const MARKER: &str = "reconcile-dock-manifest-goal";
    let plan = StreamPlan::current_authored_user(
        MARKER,
        vec![
            blocked_report(MARKER, "block-1", "I need the dock manifest."),
            StreamResponse::completes(MARKER, ["I need the dock manifest from you."]),
            blocked_report(MARKER, "block-2", "Still waiting on a manifest from you."),
            StreamResponse::completes(MARKER, ["Please send the manifest."]),
        ],
    );
    let Booted {
        backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-reworded-block", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: reconcile the manifest")),
        Some(GoalStatus::Active),
        None,
        None,
    )
    .await
    .unwrap();

    let (goal, continuations) = goal_when(&actors, &session, |goal, requests| {
        goal["status"] == "blocked" && !requests.is_empty() && all_terminal(requests)
    })
    .await;
    assert_eq!(goal["blocked_reason"], "I need the dock manifest.");
    assert_eq!(continuations.len(), 1, "one report stops continuation");
    assert_eq!(backend.observed_requests(MARKER), 2);

    wait_for_observed_goal_root(&actors, &session).await;
    gents::operations::request::send(
        &actors.fixture.access,
        &actors.fixture.user,
        gents_protocol::operations::request::MessageSendInput {
            node_did: actors.node_did().into(),
            session_id: Some(session.clone()),
            agent_did: Some(actors.agent_did().into()),
            request_id: Some("goal-reworded-block-answer".into()),
            content: "The manifest is on its way.".into(),
            delivery: gents_protocol::operations::request::DeliveryChoice::Queue,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let (goal, continuations) = goal_when(&actors, &session, |goal, requests| {
        goal["status"] == "blocked"
            && goal["blocked_reason"] == "Still waiting on a manifest from you."
            && all_terminal(requests)
    })
    .await;
    assert_eq!(goal["status"], "blocked");
    assert_eq!(
        continuations.len(),
        2,
        "the message resumed the Goal for one more turn"
    );
    assert_eq!(backend.observed_requests(MARKER), 4);
    runtime.shutdown().await;
}

/// A Goal whose budget is reached gets exactly one wrap-up turn and then
/// pauses at its budget.
#[nuclei::test(threads = 2)]
async fn a_goal_that_reaches_its_budget_gets_one_wrapup_turn_then_pauses() {
    const MARKER: &str = "tally-pallet-goal";
    let plan = StreamPlan::current_authored_user(
        MARKER,
        vec![
            StreamResponse::completes(MARKER, ["Counted the first pallet."]),
            StreamResponse::completes(MARKER, ["Done: one pallet. Next: the rest."]),
        ],
    );
    let Booted {
        backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-budget-wrapup", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: tally every pallet")),
        Some(GoalStatus::Active),
        Some(Some(1)),
        None,
    )
    .await
    .unwrap();

    let (goal, continuations) = goal_when(&actors, &session, |goal, requests| {
        goal["status"] == "budget_limited"
            && goal["wrapup_completed"] == true
            && all_terminal(requests)
    })
    .await;
    assert_eq!(goal["wrapup_requested"], true);
    let wrapups = continuations
        .iter()
        .filter(|request| {
            request
                .input
                .as_ref()
                .and_then(|input| input.goal_continuation.as_ref())
                .is_some_and(|facts| facts.wrapup)
        })
        .count();
    assert_eq!(continuations.len(), 2, "one turn over budget, one wrap-up");
    assert_eq!(wrapups, 1);
    assert_eq!(backend.observed_requests(MARKER), 2);
    runtime.shutdown().await;
}

/// The same `goal update` call with nothing to change: the Goal handler
/// refuses it with the same answer every time, so the turn repeats its
/// previous turn in name, arguments and result.
fn repeated_call(marker: &str, id: &str) -> StreamResponse {
    StreamResponse::streams(
        marker,
        vec![StreamChunk::tool_call(
            id,
            "goal",
            r#"{"argv":["update"]}"#.to_owned(),
        )],
    )
}

/// One goal turn that makes the same refused `goal update` call, then ends.
fn repeated_turn(marker: &str, turn: usize) -> [StreamResponse; 2] {
    [
        repeated_call(marker, &format!("repeat-{turn}")),
        StreamResponse::completes(marker, ["Checked the goal again."]),
    ]
}

fn last_failure_when_paused(goal: &serde_json::Value) -> bool {
    goal["status"] == "paused"
}

/// The Goal, with the session's goal requests and their tool calls: what a
/// failed assertion shows.
async fn goal_failure(actors: &RequestActors, session: &str) -> serde_json::Value {
    let session = escape_graphql_string(session);
    let data = actors
        .fixture
        .access
        .execute(&format!(
            r#"{{ Goal(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ status last_failure blocked_reason progress_record }}
                AgentRequest(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ request_id lifecycle_state failure_reason }}
                AgentToolCall(filter: {{ session_id: {{ _eq: "{session}" }} }}) {{ request_id tool_name lifecycle_state terminal_output }} }}"#
        ))
        .await
        .unwrap();
    let mut goal = data["data"]["Goal"][0].clone();
    goal["requests"] = data["data"]["AgentRequest"].clone();
    goal["tool_calls"] = data["data"]["AgentToolCall"].clone();
    goal
}

/// A model that never reports blocked and repeats the same tool call with the
/// same result is paused by the harness after `NO_PROGRESS_LIMIT` turns
/// without progress (Lean `GoalProgress.step`), whatever it says.
#[nuclei::test(threads = 2)]
async fn a_goal_that_repeats_the_same_call_is_paused_for_no_progress() {
    const MARKER: &str = "count-bins-goal";
    let limit = usize::try_from(gents_observe::goal::progress::NO_PROGRESS_LIMIT).unwrap();
    let plan = StreamPlan::new(
        MARKER,
        (0..limit + 2)
            .flat_map(|turn| repeated_turn(MARKER, turn))
            .collect(),
    );
    let Booted {
        backend: _backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-no-progress", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: count every bin")),
        Some(GoalStatus::Active),
        None,
        None,
    )
    .await
    .unwrap();

    let (_, continuations) = goal_when(&actors, &session, |goal, requests| {
        last_failure_when_paused(goal) && all_terminal(requests)
    })
    .await;
    let goal = goal_failure(&actors, &session).await;
    assert_eq!(goal["last_failure"], "no_progress", "{goal:#}");
    assert!(
        (limit..=limit + 1).contains(&continuations.len()),
        "paused after {} continuations, limit {limit}",
        continuations.len()
    );
    runtime.shutdown().await;
}

/// The user resumes the paused Goal from the session's opening request.
async fn resume(actors: &RequestActors, session: &str) {
    let opening = session.replace("-session", "-opening");
    gents_observe::goal::resume_goal_request(
        &actors.fixture.access,
        &actors.fixture.user,
        actors.node_did(),
        session,
        &opening,
    )
    .await
    .unwrap();
}

async fn set_policy(
    access: &gents_store::config_client::ConfigAccess,
    actors: &RequestActors,
    session: &str,
    on_blocked: gents_protocol::goal::OnBlocked,
) -> Result<
    gents_protocol::goal::GoalStopPolicy,
    gents_protocol::operations::goal::GoalOperationError,
> {
    gents_observe::operations::goal::set_stop_policy(
        access,
        actors.node_did(),
        session,
        &gents_protocol::operations::goal::GoalStopPolicyInput {
            on_blocked: Some(on_blocked),
            ..Default::default()
        },
    )
    .await
}

/// `confirm_once`: the first blocked report gets one confirmation turn and
/// the Goal stays active; the report in that turn pauses it.
#[nuclei::test(threads = 2)]
async fn confirm_once_pauses_on_the_second_blocked_report() {
    const MARKER: &str = "label-crates-goal";
    let plan = StreamPlan::new(
        MARKER,
        vec![
            blocked_report(MARKER, "block-1", "I need the label printer."),
            StreamResponse::completes(MARKER, ["Checking once more."]),
            blocked_report(MARKER, "block-2", "The printer is still offline."),
            StreamResponse::completes(MARKER, ["I need the printer."]),
        ],
    );
    let Booted {
        backend: _backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-confirm-once", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: label every crate")),
        Some(GoalStatus::Paused),
        None,
        None,
    )
    .await
    .unwrap();
    set_policy(
        &actors.fixture.access,
        &actors,
        &session,
        gents_protocol::goal::OnBlocked::ConfirmOnce,
    )
    .await
    .unwrap();
    resume(&actors, &session).await;

    let (goal, continuations) = goal_when(&actors, &session, |goal, requests| {
        (goal["status"] == "blocked" || goal["status"] == "paused") && all_terminal(requests)
    })
    .await;
    let shown = goal_failure(&actors, &session).await;
    assert_eq!(goal["status"], "blocked", "{shown:#}");
    assert_eq!(goal["blocked_reason"], "The printer is still offline.");
    assert_eq!(
        continuations.len(),
        2,
        "one confirmation turn, then the pause"
    );
    runtime.shutdown().await;
}

/// `keep_trying`: blocked reports are kept for the user and the Goal goes
/// on; repeating them makes no progress, so the harness still pauses it.
#[nuclei::test(threads = 2)]
async fn keep_trying_continues_past_blocked_reports_until_no_progress() {
    const MARKER: &str = "sort-mail-goal";
    let limit = usize::try_from(gents_observe::goal::progress::NO_PROGRESS_LIMIT).unwrap();
    let plan = StreamPlan::new(
        MARKER,
        (0..limit + 2)
            .flat_map(|turn| {
                [
                    blocked_report(MARKER, &format!("block-{turn}"), "I need the mail key."),
                    StreamResponse::completes(MARKER, ["Trying again."]),
                ]
            })
            .collect(),
    );
    let Booted {
        backend: _backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-keep-trying", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: sort the mail")),
        Some(GoalStatus::Paused),
        None,
        None,
    )
    .await
    .unwrap();
    set_policy(
        &actors.fixture.access,
        &actors,
        &session,
        gents_protocol::goal::OnBlocked::KeepTrying,
    )
    .await
    .unwrap();
    resume(&actors, &session).await;

    let (_, continuations) = goal_when(&actors, &session, |goal, requests| {
        last_failure_when_paused(goal) && all_terminal(requests)
    })
    .await;
    let goal = goal_failure(&actors, &session).await;
    assert_eq!(goal["last_failure"], "no_progress", "{goal:#}");
    assert_eq!(goal["blocked_reason"], "I need the mail key.");
    assert!(
        continuations.len() > 1,
        "blocked reports did not stop the goal"
    );
    runtime.shutdown().await;
}

/// Who may create and then change a Goal's stop policy, replayed in the order
/// the Lean access rule (`goal_policies`) decides it: the working Agent can
/// neither create its Goal's policy nor change one its user set.
#[nuclei::test(threads = 2)]
async fn the_working_agent_cannot_loosen_its_goal_policy() {
    const MARKER: &str = "audit-ledger-goal";
    let plan = StreamPlan::current_authored_user(MARKER, vec![]);
    let Booted {
        backend: _backend,
        actors,
        runtime,
        session,
        _db,
    } = boot("goal-policy-access", plan).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: audit the ledger")),
        Some(GoalStatus::Paused),
        None,
        None,
    )
    .await
    .unwrap();
    for case in gents_lean_vocab::families::contracts_goal_policy_access::cases() {
        let access = match case.input.actor.as_str() {
            "working_agent" => &actors.agent_access,
            "user" => &actors.fixture.access,
            other => panic!("unknown modeled actor {other}"),
        };
        let allowed = set_policy(
            access,
            &actors,
            &session,
            gents_protocol::goal::OnBlocked::ConfirmOnce,
        )
        .await
        .is_ok();
        case.check(allowed);
    }
    runtime.shutdown().await;
}

async fn wait_for_observed_goal_root(actors: &RequestActors, session: &str) {
    let mut changes = actors
        .fixture
        .access
        .subscribe_changes("GoalObservation")
        .await;
    let mut last_answer = String::new();
    let mut deadline = nuclei::time::Instant::now() + STALL_CEILING;
    loop {
        let state = gents_observe::goal::load_client_session_goal_observation_state(
            &actors.fixture.access,
            &actors.fixture.user,
            actors.node_did(),
            session,
        )
        .await
        .unwrap();
        if let gents_observe::goal::SessionGoalObservationState::Observed(observation) = &state {
            if observation
                .goal
                .as_ref()
                .and_then(|goal| goal.assignment_root_request_doc_id.as_ref())
                .is_some()
            {
                return;
            }
        }
        let rendered = format!("{state:?}");
        if rendered != last_answer {
            last_answer = rendered;
            deadline = nuclei::time::Instant::now() + STALL_CEILING;
        }
        if nuclei::time::timeout_at(deadline, changes.recv())
            .await
            .is_err()
        {
            panic!(
                "wait_for_observed_goal_root: GoalObservation showed no bound goal for {STALL_CEILING:?}; last: {last_answer}"
            );
        }
    }
}

#[nuclei::test(threads = 2)]
async fn blocked_goal_with_mailbox_question_resumes_only_for_bound_user_message_and_completes_without_deadlock(
) {
    use gents_documents::mailbox_write_decl::{
        canonical_mailbox_write_decl, MailboxAction, MailboxKind, MailboxNotificationPolicy,
    };
    use gents_documents::{
        BuiltInTools, DatastoreToolSurfaceDocument, DatastoreTools, SurfaceToolDecl, Tools,
    };
    use gents_protocol::mailbox_question::{
        MailboxQuestion, MailboxQuestionOption, MAILBOX_QUESTION_VERSION,
    };
    use gents_protocol::operations::request::{DeliveryChoice, MessageSendInput};
    use gents_store::collection::Collection;

    const OPENING_MARKER: &str = "provision-december-starter-kits";
    const UNTAGGED_MARKER: &str = "untagged-side-question";
    const ANSWER_MARKER: &str = "confirm-mia-contractor-kit";

    let question = MailboxQuestion {
        version: MAILBOX_QUESTION_VERSION,
        prompt: "Should Mia receive the contractor starter kit?".into(),
        options: ["yes", "no"]
            .map(|id| MailboxQuestionOption {
                id: id.into(),
                label: id.into(),
                description: None,
                prompt: None,
            })
            .to_vec(),
        multi_select: false,
        allow_free_text: true,
        optional: None,
        recommended_order: None,
    };
    let plans = vec![
        StreamPlan::current_authored_user(
            OPENING_MARKER,
            vec![
                StreamResponse::streams(
                    OPENING_MARKER,
                    vec![StreamChunk::tool_call(
                        "goal-create-1",
                        "goal",
                        serde_json::json!({
                            "argv": ["create"],
                            "options": {
                                "objective": "Provision December starter kits",
                                "token_budget": 1_000_000
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    OPENING_MARKER,
                    vec![StreamChunk::tool_call(
                        "goal-block-1",
                        "goal",
                        serde_json::json!({
                            "argv": ["update"],
                            "options": {
                                "status": "blocked",
                                "reason": "Need confirmation on Mia's contractor kit."
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::streams(
                    OPENING_MARKER,
                    vec![StreamChunk::tool_call(
                        "mailbox-ask-1",
                        "mailbox",
                        serde_json::json!({
                            "argv": ["ask"],
                            "options": {
                                "title": "Confirm Mia's kit",
                                "question": question
                            }
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::completes(
                    OPENING_MARKER,
                    ["Paused and asked about Mia's contractor kit."],
                ),
            ],
        ),
        StreamPlan::current_authored_user(
            UNTAGGED_MARKER,
            vec![StreamResponse::completes(
                UNTAGGED_MARKER,
                ["Acknowledged side question without touching the goal."],
            )],
        ),
        StreamPlan::current_authored_user(
            ANSWER_MARKER,
            vec![
                StreamResponse::streams(
                    ANSWER_MARKER,
                    vec![StreamChunk::tool_call(
                        "goal-get-2",
                        "goal",
                        serde_json::json!({"argv": ["get"]}).to_string(),
                    )],
                ),
                StreamResponse::streams(
                    ANSWER_MARKER,
                    vec![StreamChunk::tool_call(
                        "goal-complete-2",
                        "goal",
                        serde_json::json!({
                            "argv": ["update"],
                            "options": {"status": "complete"}
                        })
                        .to_string(),
                    )],
                ),
                StreamResponse::completes(
                    ANSWER_MARKER,
                    ["Provisioned Mia's kit and marked the goal complete."],
                ),
            ],
        ),
    ];

    let backend = ScriptedBackend::start_with_plans(MODEL, plans).unwrap();
    let db = trial_store("goal-resume-mailbox-deadlock").await;
    let actors = builder_actors(&db, BACKEND, backend.endpoint(), MODEL, 1).await;
    let mut declaration = canonical_mailbox_write_decl();
    declaration.notification = Some(MailboxNotificationPolicy {
        kind: MailboxKind::Ask,
        action: MailboxAction::StartRequest,
        ..Default::default()
    });
    crate::support::fixtures::configure_agent_tools_as(
        &actors.fixture.access,
        actors.node_did(),
        actors.agent_did(),
        None,
        Tools {
            node_did: actors.node_did().into(),
            tools_id: "goal-resume-mailbox-tools".into(),
            built_ins: Some(BuiltInTools {
                enable_goal_tools: Some(true),
                enable_goal_creation: Some(true),
                ..Default::default()
            }),
            datastore: Some(DatastoreTools {
                datastore_tool_surface_ids: Some(vec!["goal-resume-mailbox".into()]),
                ..Default::default()
            }),
            ..Default::default()
        },
        vec![(
            Collection::DatastoreToolSurface,
            serde_json::to_value(DatastoreToolSurfaceDocument {
                surface_id: "goal-resume-mailbox".into(),
                node_did: actors.node_did().into(),
                display_name: None,
                enabled: true,
                entries: Some(vec![SurfaceToolDecl::Create(declaration)]),
                created_at: None,
                tags: vec![],
            })
            .unwrap(),
        )],
    )
    .await;

    let runtime = crate::support::live_inference::boot_live_agent(&db, db.node_identity.clone())
        .await
        .unwrap();
    let session = "goal-resume-mailbox-session";

    let opening = gents::operations::request::send(
        &actors.fixture.access,
        &actors.fixture.user,
        MessageSendInput {
            node_did: actors.node_did().into(),
            session_id: Some(session.into()),
            agent_did: Some(actors.agent_did().into()),
            request_id: Some("starter-kits-opening".into()),
            content: OPENING_MARKER.into(),
            delivery: DeliveryChoice::Queue,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, &opening.request_id).await,
        "completed"
    );

    let goal_query = format!(
        r#"{{ Goal(filter: {{ session_id: {{ _eq: "{}" }} }}) {{ goal_id status assignment_root_request_doc_id }} }}"#,
        escape_graphql_string(session)
    );
    let goal_data = actors.fixture.access.read_data(&goal_query).await;
    let goal_row = &goal_data["Goal"][0];
    let goal_id = goal_row["goal_id"].as_str().unwrap().to_owned();
    assert_eq!(goal_row["status"], "blocked");
    assert_eq!(
        goal_row["assignment_root_request_doc_id"].as_str(),
        Some(opening.request_doc_id.as_str())
    );

    let observed = gents_observe::goal::load_client_session_goal_observation_state(
        &actors.fixture.access,
        &actors.fixture.user,
        actors.node_did(),
        session,
    )
    .await
    .unwrap();
    let gents_observe::goal::SessionGoalObservationState::Observed(observation) = observed else {
        panic!("expected synchronously projected GoalObservation, got {observed:?}");
    };
    let observed_goal = observation
        .goal
        .as_ref()
        .expect("GoalObservation must include the created Goal");
    assert_eq!(observed_goal.snapshot.goal_id, goal_id);
    assert_eq!(
        observed_goal.assignment_root_request_doc_id.as_deref(),
        Some(opening.request_doc_id.as_str())
    );

    let mailbox_items = actors
        .fixture
        .access
        .read_data(&format!(
            r#"{{ MailboxItem(filter: {{ session_id: {{ _eq: "{}" }}, status: {{ _eq: "open" }} }}) {{ _docID request_id kind }} }}"#,
            escape_graphql_string(session)
        ))
        .await;
    assert_eq!(
        mailbox_items["MailboxItem"].as_array().unwrap().len(),
        1,
        "expected the open mailbox ask question on Request #1: {mailbox_items}"
    );
    assert_eq!(
        mailbox_items["MailboxItem"][0]["request_id"],
        opening.request_id
    );

    submit_user_request(
        actors.node_did(),
        &actors.fixture,
        session,
        "starter-kits-untagged",
        UNTAGGED_MARKER,
        QueueDelivery::Queue,
    )
    .await;
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, "starter-kits-untagged").await,
        "completed"
    );
    let after_untagged = actors.fixture.access.read_data(&goal_query).await;
    assert_eq!(
        after_untagged["Goal"][0]["status"], "blocked",
        "an untagged message must not resume a bound blocked Goal"
    );

    let answer = gents::operations::request::send(
        &actors.fixture.access,
        &actors.fixture.user,
        MessageSendInput {
            node_did: actors.node_did().into(),
            session_id: Some(session.into()),
            agent_did: Some(actors.agent_did().into()),
            request_id: Some("starter-kits-answer".into()),
            content: ANSWER_MARKER.into(),
            delivery: DeliveryChoice::Queue,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let bound_assignment = answer
        .input
        .as_ref()
        .and_then(|input| input.goal_assignment.as_ref())
        .expect("request::send must bind input.goal_assignment from GoalObservation");
    assert_eq!(bound_assignment.goal_id, goal_id);
    assert_eq!(
        bound_assignment.root_request_doc_id.as_deref(),
        Some(opening.request_doc_id.as_str())
    );
    assert_eq!(
        wait_for_request_terminal(&actors.fixture.access, &answer.request_id).await,
        "completed"
    );

    let final_goal = actors.fixture.access.read_data(&goal_query).await;
    assert_eq!(
        final_goal["Goal"][0]["status"], "complete",
        "bound user reply must resume the blocked Goal and allow completing it without deadlock"
    );

    let tool_data = actors
        .fixture
        .access
        .read_data(&format!(
            r#"{{
                AgentToolCall(filter: {{ request_id: {{ _eq: "{0}" }} }}) {{ _docID tool_call_id tool_name lifecycle_state }}
                AgentOutputSegment(filter: {{ request_doc_id: {{ _eq: "{1}" }} }}) {{ source payload }}
            }}"#,
            escape_graphql_string(&answer.request_id),
            escape_graphql_string(&answer.request_doc_id),
        ))
        .await;
    let calls = tool_data["AgentToolCall"].as_array().unwrap();
    let segments = tool_data["AgentOutputSegment"].as_array().unwrap();
    let tool_output = |tool_call_id: &str| -> serde_json::Value {
        let call = calls
            .iter()
            .find(|call| call["tool_call_id"] == tool_call_id)
            .unwrap_or_else(|| panic!("tool call {tool_call_id} missing: {calls:?}"));
        assert_eq!(call["lifecycle_state"], "completed", "{call}");
        let doc_id = call["_docID"].as_str().unwrap();
        let payload: String = segments
            .iter()
            .filter(|segment| segment["source"]["tool_call_doc_id"] == doc_id)
            .filter_map(|segment| segment["payload"].as_str())
            .collect();
        serde_json::from_str(&payload).unwrap_or_else(|error| {
            panic!("invalid JSON for {tool_call_id} ({payload:?}): {error}")
        })
    };
    let get_result = tool_output("goal-get-2");
    assert_eq!(get_result["read_only"], false, "{get_result}");
    assert_eq!(get_result["status"], "active", "{get_result}");

    let complete_result = tool_output("goal-complete-2");
    assert_eq!(complete_result["accepted"], true, "{complete_result}");
    assert_eq!(complete_result["status"], "complete", "{complete_result}");

    runtime.shutdown().await;
}

/// A Goal turn that asks a required question with `ask` holds the Goal: the request `ask`
/// stamps on the question is the parent the Goal would continue from, so nothing continues from
/// that turn. The answer's turn is the parent of the next continuation.
#[nuclei::test(threads = 2)]
async fn a_goal_turn_that_asks_holds_the_goal_until_the_answer() {
    use gents_protocol::operations::question::{QuestionListInput, QuestionListScope};
    use gents_protocol::operations::request::{DeliveryChoice, MessageSendInput};
    use gents_protocol::question::QuestionResponse;
    use gents_protocol::request_input::RequestInput;
    use gents_session::operations::question;

    const MARKER: &str = "choose-pallet-size-goal";
    const DECISION: &str = "Decision on Pallets";
    let ask = serde_json::json!({
        "title": "Pallets",
        "question": {"prompt": "Which pallet size?", "options": [
            {"id": "small", "label": "Small"},
            {"id": "large", "label": "Large"}
        ]},
    });
    let complete = serde_json::json!({"argv": ["update"], "options": {"status": "complete"}});
    let plans = vec![
        StreamPlan::current_authored_user(
            MARKER,
            vec![
                StreamResponse::streams(
                    MARKER,
                    vec![StreamChunk::tool_call("ask-1", "ask", ask.to_string())],
                ),
                StreamResponse::completes(MARKER, ["Asked which pallet size to use."]),
                StreamResponse::streams(
                    MARKER,
                    vec![StreamChunk::tool_call(
                        "complete-1",
                        "goal",
                        complete.to_string(),
                    )],
                ),
                StreamResponse::completes(MARKER, ["Packed the small pallets."]),
            ],
        ),
        StreamPlan::current_authored_user(
            DECISION,
            vec![StreamResponse::completes(DECISION, ["Small it is."])],
        ),
    ];
    let Booted {
        backend,
        actors,
        runtime,
        session,
        _db,
    } = boot_with("goal-core-question", plans).await;
    seed_goal_from_access(
        &actors.agent_access,
        actors.node_did(),
        &session,
        Some(&format!("{MARKER}: pack the pallets")),
        Some(GoalStatus::Active),
        None,
        None,
    )
    .await
    .unwrap();

    let (_, asking) = goal_when(&actors, &session, |_, requests| {
        requests.len() == 1 && all_terminal(requests)
    })
    .await;
    let asking = &asking[0];
    let listed = question::list(
        &actors.fixture.access,
        &QuestionListInput {
            node_did: actors.node_did().into(),
            scope: QuestionListScope::All,
            limit: 10,
        },
    )
    .await
    .unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    let asked = &listed[0];
    assert_eq!(asked.status, "open");
    assert_eq!(
        asked.request_id.as_deref(),
        Some(asking.request_id.as_str()),
        "ask stamps the Goal turn's request"
    );

    wait_for_observed_goal_root(&actors, &session).await;
    let reply = question::prepare_reply(
        asked,
        QuestionResponse {
            option_ids: vec!["small".into()],
            ..Default::default()
        },
    )
    .unwrap();
    let answer = gents::operations::request::send(
        &actors.fixture.access,
        &actors.fixture.user,
        MessageSendInput {
            node_did: reply.node_did,
            session_id: Some(reply.session_id),
            agent_did: Some(reply.agent_did),
            request_id: Some("goal-core-question-answer".into()),
            content: reply.content,
            input: RequestInput {
                question_reply: Some(reply.question_reply),
                ..Default::default()
            },
            mailbox_item_id: Some(reply.question_doc_id),
            delivery: DeliveryChoice::Queue,
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let (_, continuations) = goal_when(&actors, &session, |goal, requests| {
        goal["status"] == "complete" && all_terminal(requests)
    })
    .await;
    let continued_from = |parent: &str| {
        continuations
            .iter()
            .filter(|request| request.runtime_source_request_id.as_deref() == Some(parent))
            .count()
    };
    assert_eq!(continuations.len(), 2, "{continuations:?}");
    assert_eq!(
        continued_from(&asking.request_id),
        0,
        "the open question held the Goal"
    );
    assert_eq!(
        continued_from(&answer.request_id),
        1,
        "the answer's turn continued it"
    );
    assert_eq!(backend.observed_requests(DECISION), 1);
    runtime.shutdown().await;
}
