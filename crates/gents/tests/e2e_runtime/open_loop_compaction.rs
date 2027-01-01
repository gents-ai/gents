//! A Claude request whose thinking tool loop crosses the compaction threshold
//! while it runs compacts and completes: with a summary, without one, again and
//! again, and across a restart. Real embedded runtime over the scripted Claude
//! Messages backend.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use gents::runtime::agent::DocumentRuntimeOptions;
use gents::test_support::running_runtime::{AgentRuntimeHome, BootedRuntime, ProviderWire};
use gents_documents::{
    apply_desired_state_plan, read_desired_state_record_in_txn, DesiredStateApplyDocument,
    DesiredStateApplyPlan, FileToolMode, FileTools, HostTools, Tools,
};
use gents_inference::test_support::scripted_backend::{
    ScriptedBackend, StreamChunk, StreamResponse,
};
use gents_protocol::document_query::{
    fields::agent_request as request_fields, Filter, Query, Selection,
};
use gents_protocol::request_input::{
    QueueDelivery, QueuePolicy, QueueSource, RequestInput, RequestQueue,
};
use gents_protocol::request_lifecycle::RequestLifecycleState;
use gents_store::collection::Collection;
use gents_store::identity::NodeIdentity;
use gents_store::test_support::STALL_CEILING;
use gents_tools::surface::ToolCeiling;
use nuclei::sync::Notify;
use serde_json::{json, Value};

use super::memory_recall::{call, runtime_for, set_memory_tool};
use crate::support::fixtures::configure_agent_tools_as;
use crate::support::interrupt::wait_for_request_terminal_state;

const TASK: &str = "Read every file under the tool root and report what each one holds.";
/// The parallel `read` calls of each model turn: 13 thinking turns, 51 calls.
const CALLS_PER_TURN: [usize; 13] = [1, 2, 3, 4, 8, 5, 4, 2, 2, 3, 5, 6, 6];

fn file_name(turn: usize, call: usize) -> String {
    format!("notes-{turn:02}-{call}.txt")
}

fn file_text(turn: usize, call: usize) -> String {
    // About 10 KB each and one of 16 KB: no single output is large.
    let lines = if (turn, call) == (4, 0) { 400 } else { 255 };
    (0..lines)
        .map(|line| format!("file {turn}-{call} line {line:04}: nothing unusual here\n"))
        .collect()
}

fn thinking(turn: usize) -> String {
    format!(
        "Thinking for turn {turn}. {}",
        "I should read on. ".repeat(60)
    )
}

/// The turn a model call is for and its parallel calls.
fn tool_turn(turn: usize) -> StreamResponse {
    let mut chunks = vec![StreamChunk::reasoning(thinking(turn))];
    chunks.extend((0..CALLS_PER_TURN[turn]).map(|call| {
        StreamChunk::tool_call(
            format!("toolu_{turn:02}_{call}"),
            "read",
            json!({ "path": file_name(turn, call) }).to_string(),
        )
    }));
    StreamResponse::streams("turn", chunks)
}

fn checkpoint() -> String {
    json!({
        "goal": "Report what each file holds.",
        "constraints_and_preferences": [],
        "completed_work": ["read the first files"],
        "in_progress": [],
        "blockers": [],
        "current_work": ["reading files"],
        "key_decisions": [],
        "errors_and_fixes": [],
        "verification": [],
        "uncertainties": [],
        "next_actions": ["read the remaining files"],
    })
    .to_string()
}

fn is_summary_call(body: &Value) -> bool {
    body.to_string()
        .contains("Create a continuation checkpoint as one JSON object")
}

/// Held by the first model call after a reduction, when the request is to be
/// interrupted there.
const INTERRUPT_GATE: &str = "open-loop-interrupt";

/// Held by the second model call while the user steers the request.
const STEERING_GATE: &str = "open-loop-steering";
const STEERING: &str = "Do not report the files one by one, only say whether any is unusual.";

#[derive(Clone, Copy, PartialEq)]
enum Meanwhile {
    Nothing,
    Interrupt,
    Steer,
    /// Steered, then refused a later call, then retried.
    SteerThenFail,
}

/// The model turn `Meanwhile::SteerThenFail` refuses.
const FAILED_TURN: usize = 5;
/// A fact about the task, which recall adds to its context.
const REMEMBERED: &str = "Skip anything that is not a text file.";

#[derive(Clone, Copy, PartialEq)]
enum Summaries {
    Answered,
    Refused,
}

struct Model {
    summaries_are: Summaries,
    meanwhile: Meanwhile,
    /// The Agent recalls a stored fact into the request's context.
    recalls: bool,
    interrupted: AtomicBool,
    /// Notified when the held call arrives.
    reached: Notify,
    turn: AtomicUsize,
    summaries: AtomicUsize,
    turns: Mutex<Vec<Value>>,
}

impl Model {
    fn new(summaries_are: Summaries, meanwhile: Meanwhile) -> Self {
        Self {
            summaries_are,
            meanwhile,
            recalls: false,
            interrupted: AtomicBool::new(false),
            reached: Notify::new(),
            turn: AtomicUsize::new(0),
            summaries: AtomicUsize::new(0),
            turns: Mutex::new(Vec::new()),
        }
    }

    fn answer(&self, body: &Value) -> StreamResponse {
        if is_summary_call(body) {
            self.summaries.fetch_add(1, Ordering::SeqCst);
            return match self.summaries_are {
                Summaries::Answered => StreamResponse::text(checkpoint()),
                Summaries::Refused => StreamResponse::bad_request(
                    json!({"type": "error", "error": {
                        "type": "invalid_request_error", "message": "summaries are refused",
                    }})
                    .to_string(),
                ),
            };
        }
        if self.meanwhile == Meanwhile::Interrupt
            && self.summaries.load(Ordering::SeqCst) > 0
            && !self.interrupted.swap(true, Ordering::SeqCst)
        {
            self.reached.notify_one();
            return StreamResponse::text("never sent").after(INTERRUPT_GATE);
        }
        self.turns.lock().unwrap().push(body.clone());
        let turn = self.turn.fetch_add(1, Ordering::SeqCst);
        if turn == FAILED_TURN && self.meanwhile == Meanwhile::SteerThenFail {
            return StreamResponse::bad_request(
                json!({"type": "error", "error": {
                    "type": "invalid_request_error", "message": "this call is refused",
                }})
                .to_string(),
            );
        }
        if turn == 1 && matches!(self.meanwhile, Meanwhile::Steer | Meanwhile::SteerThenFail) {
            self.reached.notify_one();
            tool_turn(turn).after(STEERING_GATE)
        } else if turn < CALLS_PER_TURN.len() {
            tool_turn(turn)
        } else {
            StreamResponse::text("Every file holds nothing unusual.")
        }
    }
}

fn without_cache_markers(value: &Value) -> Value {
    match value {
        Value::Array(items) => items.iter().map(without_cache_markers).collect(),
        Value::Object(fields) => fields
            .iter()
            .filter(|(name, _)| *name != "cache_control")
            .map(|(name, value)| (name.clone(), without_cache_markers(value)))
            .collect(),
        other => other.clone(),
    }
}

fn blocks(message: &Value) -> Vec<Value> {
    message["content"].as_array().cloned().unwrap_or_default()
}

fn ids(message: &Value, kind: &str, key: &str) -> Vec<String> {
    blocks(message)
        .iter()
        .filter(|block| block["type"] == kind)
        .map(|block| block[key].as_str().unwrap().to_owned())
        .collect()
}

/// Claude's rules for the bodies the runtime sent: every call is answered by
/// the next message, and a thinking block follows exactly the messages it was
/// generated after.
fn assert_valid_claude_wire(bodies: &[Value]) {
    let messages = |body: &Value| {
        without_cache_markers(&body["messages"])
            .as_array()
            .unwrap()
            .clone()
    };
    let mut replayed = 0;
    for (index, body) in bodies.iter().enumerate() {
        let sent = messages(body);
        assert_eq!(sent[0]["role"], "user", "call {index}");
        for (position, message) in sent.iter().enumerate() {
            let mut called = ids(message, "tool_use", "id");
            if !called.is_empty() {
                // Claude merges consecutive user messages into one turn.
                let mut answered = sent[position + 1..]
                    .iter()
                    .take_while(|message| message["role"] == "user")
                    .flat_map(|message| ids(message, "tool_result", "tool_use_id"))
                    .collect::<Vec<_>>();
                called.sort();
                answered.sort();
                assert_eq!(called, answered, "call {index} message {position}");
            }
            for block in blocks(message) {
                let Some(text) = block["thinking"].as_str() else {
                    continue;
                };
                let generated_by = (0..CALLS_PER_TURN.len())
                    .find(|turn| thinking(*turn) == text)
                    .expect("a thinking block the model generated");
                assert_eq!(
                    sent[..position],
                    messages(&bodies[generated_by])[..],
                    "call {index} carries turn {generated_by}'s thinking after a changed prefix"
                );
                replayed += 1;
            }
        }
    }
    assert!(replayed > 0, "no thinking was ever sent back");
}

async fn set_context_budget(home: &AgentRuntimeHome, (context_window, max_output): (u64, u64)) {
    let node_did = home.home.node_did();
    let profile_id = format!("{}:inference", home.binding.agent_did);
    home.home
        .user_access
        .transact_signed_conflict_rebuild("test.open_loop.profile", |txn| {
            let profile_id = &profile_id;
            Box::pin(async move {
                let (_, mut profile) = read_desired_state_record_in_txn(
                    txn,
                    Collection::InferenceProfile,
                    node_did,
                    profile_id,
                )
                .await?
                .expect("the default Agent's inference profile");
                profile["context_window"] = json!(context_window);
                profile["max_output_tokens"] = json!(max_output);
                let plan = DesiredStateApplyPlan::new(vec![DesiredStateApplyDocument {
                    collection: Collection::InferenceProfile,
                    add: profile.clone(),
                    update: profile,
                }])?;
                apply_desired_state_plan(
                    txn,
                    &plan,
                    &gents_inference::resolved::ProviderProfilePolicy,
                )
                .await
            })
        })
        .await
        .unwrap();
}

/// The profile of the request that failed on main.
const AGENT_PROFILE: (u64, u64) = (300_000, 64_000);
/// A budget the same loop crosses again and again.
const SMALL_PROFILE: (u64, u64) = (100_000, 16_000);

struct Run {
    state: RequestLifecycleState,
    failure: String,
    turns: Vec<Value>,
    summaries: usize,
}

impl Run {
    /// How many model calls followed a reduction: their transcript did not grow.
    fn reductions(&self) -> usize {
        let length = |body: &Value| body["messages"].as_array().map_or(0, Vec::len);
        self.turns
            .windows(2)
            .filter(|pair| length(&pair[1]) <= length(&pair[0]))
            .count()
    }

    /// No reduction of a running request may drop its task or its context.
    fn assert_every_call_states_the_request(&self) {
        for (call, body) in self.turns.iter().enumerate() {
            // The system prompt names these tags too.
            let body = body["messages"].to_string();
            assert!(body.contains(TASK), "call {call} lost the task");
            assert!(
                body.contains("<context>"),
                "call {call} lost the runtime context"
            );
        }
    }

    /// A second copy behind the summary would read as a newer instruction.
    fn assert_no_call_repeats_the_task(&self) {
        for (call, body) in self.turns.iter().enumerate() {
            let stated = body["messages"].to_string().matches(TASK).count();
            assert_eq!(stated, 1, "call {call} states the task {stated} times");
        }
    }

    fn assert_completed(&self) {
        assert_eq!(
            self.state,
            RequestLifecycleState::Completed,
            "after {} model calls and {} summary calls: {}",
            self.turns.len(),
            self.summaries,
            self.failure,
        );
        assert_eq!(self.turns.len(), CALLS_PER_TURN.len() + 1);
        assert_valid_claude_wire(&self.turns);
        let last = self.turns.last().unwrap().to_string();
        assert!(last.contains(TASK), "the continuation carries the task");
    }
}

async fn submit_retry(home: &AgentRuntimeHome, parent_doc: &str) -> String {
    use gents_protocol::request_admission::{AgentRequestAdmissionRecord, RequestPurpose};
    use gents_session::request::lifecycle::{
        build_signed_client_request, submit_client_request, ExecutionOrigin, RequestIdentity,
        RequestSigner, RequestSpec, RetryLink,
    };
    let user_did = home.home.user.did();
    let mut spec = RequestSpec::new(
        RequestPurpose::Normal,
        RequestIdentity {
            request_id: "open-loop-retry".into(),
            node_did: home.home.node_did().into(),
            requester_did: Some(user_did.into()),
            agent_did: home.binding.agent_did.clone(),
            session_id: "open-loop".into(),
            content: TASK.into(),
            execution_origin: ExecutionOrigin::Interactive,
            created_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        },
        AgentRequestAdmissionRecord::client(user_did),
    );
    spec.retry = Some(RetryLink {
        parent_request_id: Some("open-loop-request".into()),
        parent_request_doc_id: Some(parent_doc.into()),
        root_request_id: "open-loop-request".into(),
        retry_count: 1,
    });
    let access = &home.home.user_access;
    let create =
        build_signed_client_request(access, spec, RequestSigner::Identity(&home.home.user))
            .await
            .unwrap();
    submit_client_request(access, &create).await.unwrap();
    home.request_doc("open-loop-retry").await
}

/// Stores a fact about the task and has the Agent recall it.
async fn remember(home: &AgentRuntimeHome) {
    let agent_did = home.binding.agent_did.clone();
    set_memory_tool(
        home,
        &agent_did,
        true,
        Some(gents_documents::MemoryRecall {
            inject: Some(true),
            ..Default::default()
        }),
    )
    .await;
    // The fact is filed under a session: this request makes one and is refused
    // as stale, so it asks the model nothing.
    home.submit_request_until(
        &agent_did,
        "open-loop-memory",
        "session-memory-recall-first",
        "seed",
        Default::default(),
        Some("2000-01-01T00:00:00Z".to_owned()),
    )
    .await;
    let tool = gents_tools::memory::build_memory_tool(
        home.home.node.clone(),
        home.home.node_did().to_owned(),
        agent_did.clone(),
        home.agent.as_ref(),
    )
    .await
    .expect("build the memory tool");
    call(
        tool.as_ref(),
        json!({"action": "remember", "text": format!("{TASK} {REMEMBERED}")}),
        runtime_for(&agent_did, "open-loop-memory"),
    )
    .await;
}

async fn run(model: Model, profile: (u64, u64), task: &str) -> Run {
    let root = tempfile::tempdir().unwrap();
    for (turn, calls) in CALLS_PER_TURN.iter().enumerate() {
        for call in 0..*calls {
            std::fs::write(
                root.path().join(file_name(turn, call)),
                file_text(turn, call),
            )
            .unwrap();
        }
    }
    let model = Arc::new(model);
    let answering = model.clone();
    let backend = ScriptedBackend::builder("default")
        .without_usage()
        .respond(move |body| Some(answering.answer(body)))
        .start()
        .unwrap();
    let home =
        AgentRuntimeHome::start_on("open-loop", backend.endpoint(), ProviderWire::Claude).await;
    set_context_budget(&home, profile).await;
    let agent_did = home.binding.agent_did.clone();
    let node_did = home.home.node_did();
    configure_agent_tools_as(
        &home.home.user_access,
        node_did,
        &agent_did,
        None,
        Tools {
            tools_id: format!("{agent_did}:tools"),
            node_did: node_did.to_owned(),
            host: Some(HostTools {
                root: Some(root.path().display().to_string()),
                files: Some(FileTools {
                    mode: FileToolMode::ReadOnly,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    if model.recalls {
        remember(&home).await;
    }
    let options = || DocumentRuntimeOptions {
        tool_ceiling: ToolCeiling::readonly_at(root.path().to_path_buf()),
        ..Default::default()
    };
    let mut runtime = BootedRuntime::boot(&home, options()).await;

    let request = home
        .submit_request(&agent_did, "open-loop-request", "open-loop", task)
        .await;
    if matches!(model.meanwhile, Meanwhile::Steer | Meanwhile::SteerThenFail) {
        nuclei::time::timeout(STALL_CEILING, model.reached.notified())
            .await
            .expect("no second model call");
        let input = RequestInput {
            queue: Some(RequestQueue {
                delivery: QueueDelivery::Steer,
                policy: QueuePolicy::Append,
                source: QueueSource::User,
                position: None,
                key: None,
                queued_after_request_id: None,
                interrupted_request_id: None,
                background_completion_wake_version: None,
            }),
            ..Default::default()
        };
        home.submit_request_with_input(&agent_did, "open-loop-steer", "open-loop", STEERING, input)
            .await;
        backend.release(STEERING_GATE);
    }
    if model.meanwhile == Meanwhile::Interrupt {
        nuclei::time::timeout(STALL_CEILING, model.reached.notified())
            .await
            .expect("no model call followed a reduction");
        runtime.shutdown().await.unwrap();
        runtime = BootedRuntime::boot(&home, options()).await;
    }
    let mut state = wait_for_request_terminal_state(&home.home.user_access, &request).await;
    let mut request = request;
    if model.meanwhile == Meanwhile::SteerThenFail {
        assert_eq!(state, RequestLifecycleState::Failed);
        request = submit_retry(&home, &request).await;
        state = wait_for_request_terminal_state(&home.home.user_access, &request).await;
    }
    let query = Query::select(Selection::new().field(request_fields::FAILURE_REASON))
        .filter(Filter::eq(request_fields::DOC_ID, request.as_str()))
        .render();
    let row = home.home.user_access.read(&query).await.unwrap();
    let failure = row["data"]["AgentRequest"][0]["failure_reason"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    runtime.shutdown().await.unwrap();
    let turns = model.turns.lock().unwrap().clone();
    let summaries = model.summaries.load(Ordering::SeqCst);
    Run {
        state,
        failure,
        turns,
        summaries,
    }
}

#[nuclei::test]
async fn a_thinking_tool_loop_over_the_threshold_compacts_and_completes() {
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::Nothing),
        AGENT_PROFILE,
        TASK,
    )
    .await;
    run.assert_completed();
    run.assert_every_call_states_the_request();
    run.assert_no_call_repeats_the_task();
    assert!(run.summaries >= 1, "compacted");
    assert!(run.reductions() >= 1);
}

#[nuclei::test]
async fn one_request_reduces_its_open_loop_three_times() {
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::Nothing),
        SMALL_PROFILE,
        TASK,
    )
    .await;
    run.assert_completed();
    run.assert_every_call_states_the_request();
    run.assert_no_call_repeats_the_task();
    assert!(run.reductions() >= 3, "{}", run.reductions());
}

#[nuclei::test]
async fn refused_summaries_leave_a_digest_the_request_continues_from() {
    let run = run(
        Model::new(Summaries::Refused, Meanwhile::Nothing),
        SMALL_PROFILE,
        TASK,
    )
    .await;
    run.assert_completed();
    run.assert_every_call_states_the_request();
    assert!(run.reductions() >= 3, "{}", run.reductions());
    assert!(
        run.summaries < run.reductions(),
        "a failing summary call was retried at every reduction: {} for {}",
        run.summaries,
        run.reductions(),
    );
}

#[nuclei::test]
async fn steering_sent_mid_loop_survives_every_reduction() {
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::Steer),
        SMALL_PROFILE,
        TASK,
    )
    .await;
    run.assert_completed();
    run.assert_every_call_states_the_request();
    assert!(run.reductions() >= 3, "{}", run.reductions());
    let steered = run
        .turns
        .iter()
        .position(|body| body.to_string().contains(STEERING))
        .expect("the steering reached the model");
    for (call, body) in run.turns.iter().enumerate().skip(steered) {
        assert!(
            body.to_string().contains(STEERING),
            "call {call} lost the steering"
        );
    }
}

#[nuclei::test]
async fn a_retry_still_carries_what_was_steered_into_the_request_it_retries() {
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::SteerThenFail),
        SMALL_PROFILE,
        TASK,
    )
    .await;
    assert_eq!(
        run.state,
        RequestLifecycleState::Completed,
        "{}",
        run.failure
    );
    assert!(run.reductions() >= 2, "{}", run.reductions());
    let last = run.turns.last().unwrap().to_string();
    assert!(last.contains(STEERING), "the retry lost the steering");
}

#[nuclei::test]
async fn recalled_memory_survives_every_reduction() {
    let model = Model {
        recalls: true,
        ..Model::new(Summaries::Answered, Meanwhile::Nothing)
    };
    let run = run(model, SMALL_PROFILE, TASK).await;
    run.assert_completed();
    assert!(run.reductions() >= 3, "{}", run.reductions());
    for (call, body) in run.turns.iter().enumerate() {
        assert!(
            body["messages"].to_string().contains(REMEMBERED),
            "call {call} lost the recalled memory"
        );
    }
}

#[nuclei::test]
async fn a_request_interrupted_after_a_reduction_resumes_and_reduces_again() {
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::Interrupt),
        SMALL_PROFILE,
        TASK,
    )
    .await;
    run.assert_completed();
    assert!(run.reductions() >= 3, "{}", run.reductions());
}

#[nuclei::test]
async fn a_prompt_over_the_budget_fails_with_the_sizes() {
    // About 80,000 tokens: over the 75,000 the profile budgets, under its window.
    let task = "Report every file. ".repeat(17_000);
    let run = run(
        Model::new(Summaries::Answered, Meanwhile::Nothing),
        (100_000, 8_000),
        &task,
    )
    .await;
    assert_eq!(run.state, RequestLifecycleState::Failed);
    for expected in [
        "compaction_fixed_input_exceeds_budget",
        "system prompt",
        "tool schemas",
        "your prompt",
    ] {
        assert!(run.failure.contains(expected), "{}", run.failure);
    }
    assert!(run.turns.is_empty(), "nothing over the budget is sent");
}
